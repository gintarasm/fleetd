//! `fleet role` (ADR 0130, 0131, 0133, 0186; the M4b spec §4): list the roles
//! the daemon sees, show one or an agent's, and `fleet spawn --role`. The
//! daemon resolves roles; this only sends the folder project roles are
//! looked up from (`--cwd`, else the shell's cwd). Exit codes: 0 ok (load
//! errors are data), 1 unknown role, 2 usage or other error, 3 forbidden.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Args as ClapArgs, Subcommand};
use fleet_client::{Connection, Error, Result};
use fleet_proto::{
    ListRoles, RoleDetail, RoleInfo, RoleList, RoleManages, RoleSnapshot, RoleSource, RoleSpec,
    ShowRole, SpawnRole, request, response, show_role,
};
use serde_json::{Value, json};

#[derive(ClapArgs, Debug)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List the roles: user, preset, module, built-in and project
    #[command(alias = "ls")]
    List {
        /// Look up project roles from this folder (default: the current one)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Print JSON (the daemon's RoleList)
        #[arg(long)]
        json: bool,
    },
    /// Show a role's definition and instructions, or the role an agent was
    /// spawned with (`--agent`)
    Show {
        /// The role's name
        #[arg(required_unless_present = "agent", conflicts_with = "agent")]
        name: Option<String>,
        /// Show the role this agent was spawned with: its snapshot, and
        /// whether the role has changed since
        #[arg(long, value_name = "ID|NAME", conflicts_with = "cwd")]
        agent: Option<String>,
        /// Look up project roles from this folder (default: the current one)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

/// `fleet spawn --role` (the M4b spec §4): what the command line gave.
pub struct SpawnArgs {
    pub role: String,
    /// `--model`: one of the role's models (ADR 0170).
    pub model: Option<String>,
    pub vars: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub name: Option<String>,
    pub labels: HashMap<String, String>,
    pub prompt: Vec<String>,
    pub cols: u32,
    pub rows: u32,
    pub priority: i32,
    pub worktree: bool,
    pub base: Option<String>,
    pub branch: Option<String>,
}

/// `fleet spawn --role`: the daemon resolves the role, names the agent and
/// builds its command; the words are the task prompt. Prints the id.
pub fn spawn(client: &mut Connection, a: SpawnArgs) -> Result<u8> {
    let outcome = spawn_request(a).and_then(|req| {
        match client
            .call(request::Kind::SpawnRole(Box::new(req)))
            .map_err(too_old)?
        {
            response::Kind::Spawned(info) => Ok(info),
            _ => Err(Error::Protocol("unexpected reply to spawn".into())),
        }
    });
    let outcome = outcome.map(|info| {
        crate::project::stamp_spawned(client, &info);
        info.id
    });
    match outcome {
        Ok(id) => {
            println!("{id}");
            Ok(0)
        }
        Err(e) => exit_code(e),
    }
}

/// The `SpawnRole` of `a`: `--var k=v` parsed, `--cwd` made absolute, the
/// shell's cwd as `from_dir`.
fn spawn_request(a: SpawnArgs) -> Result<SpawnRole> {
    let mut vars = HashMap::new();
    for v in &a.vars {
        let Some((k, val)) = v.split_once('=') else {
            return Err(Error::Server(format!("--var {v:?}: expected NAME=VALUE")));
        };
        if vars.insert(k.to_owned(), val.to_owned()).is_some() {
            return Err(Error::Server(format!("--var {k} given twice")));
        }
    }
    let here = std::env::current_dir()?;
    let cwd = match a.cwd {
        Some(p) if p.is_absolute() => p.to_string_lossy().into_owned(),
        Some(p) => here.join(p).to_string_lossy().into_owned(),
        None => String::new(),
    };
    Ok(SpawnRole {
        role: a.role,
        vars,
        cwd,
        from_dir: here.to_string_lossy().into_owned(),
        name: a.name.unwrap_or_default(),
        labels: a.labels,
        prompt: a.prompt.join(" "),
        cols: a.cols,
        rows: a.rows,
        attach: false,
        priority: a.priority,
        new_worktree: a.worktree,
        worktree_base: a.base.unwrap_or_default(),
        worktree_branch: a.branch.unwrap_or_default(),
        model: a.model.unwrap_or_default(),
    })
}

/// The exit code of a failed role command: 3 forbidden, 1 an unknown
/// role, else 2. The daemon's text names roles, vars and files a
/// repository controls, so it is escaped before it reaches the terminal.
fn exit_code(e: Error) -> Result<u8> {
    let code = match &e {
        e if e.is_forbidden() => 3,
        Error::Server(m) if m.starts_with("unknown role ") => 1,
        _ => 2,
    };
    eprintln!("fleet: {}", cell(&e.to_string()));
    Ok(code)
}

/// Runs `fleet role`; the exit code.
pub fn run(client: &mut Connection, args: Args) -> Result<u8> {
    let outcome = match args.cmd {
        Cmd::List { cwd, json } => from_dir(cwd).and_then(|dir| list(client, dir)).map(|l| {
            if json {
                println!("{}", list_json(&l));
            } else {
                print!("{}", render_list(&l, std::io::stdout().is_terminal()));
            }
            0
        }),
        Cmd::Show {
            agent: Some(agent),
            json,
            ..
        } => crate::agent_id(client, &agent)
            .and_then(|id| show_agent(client, id))
            .map(|d| {
                if json {
                    println!("{}", detail_json(&d));
                } else {
                    print!("{}", render_snapshot(&d));
                }
                0
            }),
        Cmd::Show {
            name, cwd, json, ..
        } => from_dir(cwd)
            .and_then(|dir| show(client, name.unwrap_or_default(), dir))
            .map(|d| {
                if json {
                    println!("{}", detail_json(&d));
                } else {
                    print!("{}", render_detail(&d));
                }
                0
            }),
    };
    match outcome {
        Ok(code) => Ok(code),
        Err(e) => exit_code(e),
    }
}

/// The folder sent as `from_dir`: `--cwd` made absolute, else the cwd.
fn from_dir(cwd: Option<PathBuf>) -> Result<String> {
    let here = std::env::current_dir()?;
    let dir = match cwd {
        Some(p) if p.is_absolute() => p,
        Some(p) => here.join(p),
        None => here,
    };
    Ok(dir.to_string_lossy().into_owned())
}

/// An M4 daemon does not know the role requests.
fn too_old(e: Error) -> Error {
    match e {
        Error::Server(m) if m == "empty request" => Error::Server(
            "the daemon is too old for roles (restart it onto this fleet's fleetd: fleet daemon \
             restart)"
                .into(),
        ),
        e => e,
    }
}

fn list(client: &mut Connection, from_dir: String) -> Result<RoleList> {
    match client
        .call(request::Kind::ListRoles(ListRoles { from_dir }))
        .map_err(too_old)?
    {
        response::Kind::RoleList(l) => Ok(*l),
        _ => Err(Error::Protocol("unexpected reply to list roles".into())),
    }
}

fn show(client: &mut Connection, name: String, from_dir: String) -> Result<RoleDetail> {
    let req = ShowRole {
        target: Some(show_role::Target::Name(name)),
        from_dir,
    };
    match client
        .call(request::Kind::ShowRole(Box::new(req)))
        .map_err(too_old)?
    {
        response::Kind::RoleDetail(d) => Ok(*d),
        _ => Err(Error::Protocol("unexpected reply to show role".into())),
    }
}

fn show_agent(client: &mut Connection, agent_id: u64) -> Result<RoleDetail> {
    let req = ShowRole {
        target: Some(show_role::Target::AgentId(agent_id)),
        from_dir: String::new(),
    };
    match client
        .call(request::Kind::ShowRole(Box::new(req)))
        .map_err(too_old)?
    {
        response::Kind::RoleDetail(d) => Ok(*d),
        _ => Err(Error::Protocol("unexpected reply to show role".into())),
    }
}

fn source_name(s: i32) -> &'static str {
    match RoleSource::try_from(s) {
        Ok(RoleSource::RoleUser) => "user",
        Ok(RoleSource::RoleProject) => "project",
        Ok(RoleSource::RoleBuiltin) => "built-in",
        Ok(RoleSource::RolePreset) => "preset",
        Ok(RoleSource::RoleModule) => "module",
        _ => "",
    }
}

/// Where `r` comes from as text: [`source_name`], and for a module's role
/// the module (`module k8s`).
fn source_label(r: &RoleInfo) -> String {
    if r.module.is_empty() {
        source_name(r.source).to_owned()
    } else {
        format!("{} {}", source_name(r.source), r.module)
    }
}

fn manages_name(m: i32) -> &'static str {
    match RoleManages::try_from(m) {
        Ok(RoleManages::Fleet) => "fleet",
        Ok(RoleManages::Project) => "project",
        _ => "descendants",
    }
}

/// `NAME SOURCE PROGRAM VARS DESCRIPTION`, in the daemon's order (by source,
/// then name), then a footer naming the checkout. A load error replaces
/// the description (red on a terminal).
pub(crate) fn render_list(l: &RoleList, color: bool) -> String {
    let empty = RoleSpec::default();
    let rows: Vec<[String; 5]> = l
        .roles
        .iter()
        .map(|r| {
            let s = r.spec.as_ref().unwrap_or(&empty);
            let mut desc = if r.error.is_empty() {
                cell(&s.description)
            } else if color {
                format!("\x1b[31merror: {}\x1b[0m", cell(&r.error))
            } else {
                format!("error: {}", cell(&r.error))
            };
            if r.shadowed_by != 0 {
                let by = format!("(shadowed by {})", source_name(r.shadowed_by));
                desc = if desc.is_empty() {
                    by
                } else {
                    format!("{by} {desc}")
                };
            }
            [
                cell(&s.name),
                cell(&source_label(r)),
                cell(&s.program.join(" ")),
                if s.vars.is_empty() {
                    "-".to_owned()
                } else {
                    cell(&s.vars.join(","))
                },
                desc,
            ]
        })
        .collect();
    let header = ["NAME", "SOURCE", "PROGRAM", "VARS", "DESCRIPTION"].map(str::to_owned);
    let mut widths = [0usize; 4];
    for row in std::iter::once(&header).chain(&rows) {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in std::iter::once(&header).chain(&rows) {
        let mut line = String::new();
        for (cell, w) in row.iter().zip(widths) {
            line.push_str(&format!("{cell:<w$}  "));
        }
        line.push_str(&row[4]);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    if l.checkout.is_empty() {
        out.push_str("project roles: none (not in a git checkout)\n");
    } else {
        out.push_str(&format!(
            "project roles: {}/.fleet/roles\n",
            cell(&l.checkout)
        ));
    }
    for e in &l.errors {
        out.push_str(&format!("error: {}\n", cell(e)));
    }
    out
}

fn render_detail(d: &RoleDetail) -> String {
    let default_info = RoleInfo::default();
    let info = d.role.as_ref().unwrap_or(&default_info);
    let empty = RoleSpec::default();
    let s = info.spec.as_ref().unwrap_or(&empty);
    let mut out = String::new();
    let mut field = |k: &str, v: &str| {
        if !v.is_empty() {
            out.push_str(&format!("{k:<13} {}\n", cell(v)));
        }
    };
    field("name:", &s.name);
    if s.title != s.name {
        field("title:", &s.title);
    }
    let source = if info.path.is_empty() {
        source_label(info)
    } else {
        format!("{} ({})", source_label(info), info.path)
    };
    field("source:", &source);
    if info.shadowed_by != 0 {
        field(
            "shadowed by:",
            &format!("{} (cannot be spawned)", source_name(info.shadowed_by)),
        );
    }
    if !info.error.is_empty() {
        field("error:", &format!("{} (cannot be spawned)", info.error));
    }
    field("description:", &s.description);
    field("program:", &s.program.join(" "));
    let models: Vec<String> = s
        .models
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if i == 0 {
                format!("{m} (default)")
            } else {
                m.clone()
            }
        })
        .collect();
    field("models:", &models.join(", "));
    field("cwd:", &s.cwd);
    if s.worktree {
        field("worktree:", "yes");
    }
    field("name pattern:", &s.name_pattern);
    field("vars:", &s.vars.join(", "));
    field("labels:", &pairs(&s.labels));
    field("env:", &pairs(&s.env));
    field("spawnable by:", &s.spawnable_by.join(", "));
    field("manages:", manages_name(s.manages));
    if s.ends_on_done {
        field("ends on done:", ENDS_ON_DONE);
    }
    if s.has_instructions {
        let from = if s.instructions_file.is_empty() {
            "inline".to_owned()
        } else {
            s.instructions_file.clone()
        };
        out.push_str(&format!("instructions ({}):\n", cell(&from)));
        out.push_str(&block(&d.instructions));
        if !d.instructions.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// What `ends on done:` says (ADR 0175).
const ENDS_ON_DONE: &str = "yes (stopped once it reports done or error)";

/// `fleet role show --agent`: what the agent was spawned with.
fn render_snapshot(d: &RoleDetail) -> String {
    let empty = RoleSnapshot::default();
    let snap = d.snapshot.as_ref().unwrap_or(&empty);
    let default_info = RoleInfo::default();
    let info = snap.role.as_ref().unwrap_or(&default_info);
    let spec = info.spec.clone().unwrap_or_default();
    let mut out = String::new();
    let mut field = |k: &str, v: &str| {
        if !v.is_empty() {
            out.push_str(&format!("{k:<13} {}\n", cell(v)));
        }
    };
    field("role:", &spec.name);
    let source = if info.path.is_empty() {
        source_label(info)
    } else {
        format!("{} ({})", source_label(info), info.path)
    };
    field("source:", &source);
    field("program:", &spec.program.join(" "));
    field("model:", &snap.model);
    field("vars:", &pairs(&snap.vars));
    field("labels:", &pairs(&snap.extra_labels));
    field("cwd:", &snap.explicit_cwd);
    field("spawnable by:", &spec.spawnable_by.join(", "));
    field("manages:", manages_name(spec.manages));
    if spec.ends_on_done {
        field("ends on done:", ENDS_ON_DONE);
    }
    field("spawned:", &spawned_at(snap.spawned_unix_ms));
    field(
        "changed:",
        if d.changed_since {
            "yes: the role differs now (a restart uses the current one)"
        } else {
            "no"
        },
    );
    field("prompt:", &snap.prompt);
    if !snap.instructions.is_empty() {
        out.push_str("instructions:\n");
        out.push_str(&block(&snap.instructions));
        if !snap.instructions.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// A Unix time in ms as UTC `YYYY-MM-DD HH:MM:SS`.
fn spawned_at(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let secs = ms / 1000;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// One line of repository-controlled text, safe to print: every control
/// character escaped (a role file must not move the cursor, clear the
/// screen or forge a line of the table).
pub(crate) fn cell(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let escaped: Vec<char> = if c.is_control() {
                c.escape_default().collect()
            } else {
                vec![c]
            };
            escaped
        })
        .collect()
}

/// Multi-line text (instructions), safe to print: newlines and tabs kept,
/// other control characters escaped.
fn block(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let escaped: Vec<char> = if c.is_control() && c != '\n' && c != '\t' {
                c.escape_default().collect()
            } else {
                vec![c]
            };
            escaped
        })
        .collect()
}

fn pairs(m: &std::collections::HashMap<String, String>) -> String {
    let mut v: Vec<String> = m.iter().map(|(k, v)| format!("{k}={v}")).collect();
    v.sort();
    v.join(", ")
}

fn spec_json(s: &RoleSpec) -> Value {
    json!({
        "name": s.name,
        "title": s.title,
        "description": s.description,
        "program": s.program,
        "instructions_file": s.instructions_file,
        "has_instructions": s.has_instructions,
        "cwd": s.cwd,
        "worktree": s.worktree,
        "labels": s.labels,
        "env": s.env,
        "name_pattern": s.name_pattern,
        "vars": s.vars,
        "spawnable_by": s.spawnable_by,
        "manages": manages_name(s.manages),
        "models": s.models,
        "ends_on_done": s.ends_on_done,
    })
}

fn info_json(r: &RoleInfo) -> Value {
    json!({
        "spec": spec_json(r.spec.as_ref().unwrap_or(&RoleSpec::default())),
        "source": source_name(r.source),
        "module": r.module,
        "path": r.path,
        "error": r.error,
        "shadowed_by": source_name(r.shadowed_by),
    })
}

/// The `RoleList`, field for field; enums by name.
pub(crate) fn list_json(l: &RoleList) -> Value {
    json!({
        "roles": l.roles.iter().map(info_json).collect::<Vec<_>>(),
        "checkout": l.checkout,
        "presets_in_use": l.presets_in_use,
        "errors": l.errors,
    })
}

fn detail_json(d: &RoleDetail) -> Value {
    let mut v = json!({
        "role": info_json(d.role.as_ref().unwrap_or(&RoleInfo::default())),
        "instructions": d.instructions,
    });
    if let Some(s) = &d.snapshot {
        v["snapshot"] = json!({
            "role": info_json(s.role.as_ref().unwrap_or(&RoleInfo::default())),
            "instructions": s.instructions,
            "vars": s.vars,
            "prompt": s.prompt,
            "extra_labels": s.extra_labels,
            "explicit_cwd": s.explicit_cwd,
            "spawned_unix_ms": s.spawned_unix_ms,
            "model": s.model,
        });
        v["changed_since"] = json!(d.changed_since);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, source: RoleSource) -> RoleInfo {
        RoleInfo {
            spec: Some(RoleSpec {
                name: name.into(),
                title: name.into(),
                program: vec!["claude".into()],
                spawnable_by: vec!["any".into()],
                ..Default::default()
            }),
            source: source as i32,
            ..Default::default()
        }
    }

    #[test]
    fn the_table_shows_errors_and_shadowing() {
        let mut coder = info("coder", RoleSource::RoleProject);
        coder.spec.as_mut().unwrap().vars = vec!["issue".into(), "pr".into()];
        coder.spec.as_mut().unwrap().description = "writes code".into();
        let mut bad = info("bad", RoleSource::RoleUser);
        bad.error = "unknown key \"x\"".into();
        let mut shadowed = info("bad", RoleSource::RoleProject);
        shadowed.shadowed_by = RoleSource::RoleUser as i32;
        let l = RoleList {
            roles: vec![bad, coder, shadowed],
            checkout: "/w/repo".into(),
            presets_in_use: false,
            errors: vec!["config.toml: bad".into()],
        };
        assert_eq!(
            render_list(&l, false),
            "NAME   SOURCE   PROGRAM  VARS      DESCRIPTION\n\
             bad    user     claude   -         error: unknown key \"x\"\n\
             coder  project  claude   issue,pr  writes code\n\
             bad    project  claude   -         (shadowed by user)\n\
             project roles: /w/repo/.fleet/roles\n\
             error: config.toml: bad\n"
        );
        assert!(render_list(&l, true).contains("\x1b[31merror: unknown key"));
        let none = RoleList::default();
        assert!(
            render_list(&none, false).ends_with("project roles: none (not in a git checkout)\n")
        );
    }

    #[test]
    fn a_module_role_names_its_module_as_the_source() {
        let mut r = info("sre", RoleSource::RoleModule);
        r.module = "k8s".into();
        r.path = "/s/modules/k8s/roles/sre.toml".into();
        let mut shadowed = info("sre", RoleSource::RoleBuiltin);
        shadowed.shadowed_by = RoleSource::RoleModule as i32;
        let l = RoleList {
            roles: vec![shadowed, r.clone()],
            ..Default::default()
        };
        let table = render_list(&l, false);
        assert!(table.contains("module k8s"), "{table}");
        assert!(table.contains("(shadowed by module)"), "{table}");
        let v = list_json(&l);
        assert_eq!(v["roles"][1]["source"], "module");
        assert_eq!(v["roles"][1]["module"], "k8s");
        assert_eq!(v["roles"][0]["module"], "");
        let detail = render_detail(&RoleDetail {
            role: Some(r),
            ..Default::default()
        });
        assert!(
            detail.contains("source:       module k8s (/s/modules/k8s/roles/sre.toml)\n"),
            "{detail}"
        );
    }

    #[test]
    fn json_names_the_enums() {
        let l = RoleList {
            roles: vec![info("claude", RoleSource::RoleBuiltin)],
            ..Default::default()
        };
        let v = list_json(&l);
        assert_eq!(v["roles"][0]["source"], "built-in");
        assert_eq!(v["roles"][0]["shadowed_by"], "");
        assert_eq!(v["roles"][0]["spec"]["manages"], "descendants");
        assert_eq!(v["roles"][0]["spec"]["spawnable_by"][0], "any");
    }

    #[test]
    fn the_detail_shows_the_instructions() {
        let mut r = info("coder", RoleSource::RoleProject);
        r.path = "/w/repo/.fleet/roles/coder.toml".into();
        let s = r.spec.as_mut().unwrap();
        s.has_instructions = true;
        s.instructions_file = "coder.md".into();
        s.vars = vec!["issue".into()];
        s.manages = RoleManages::Descendants as i32;
        let d = RoleDetail {
            role: Some(r),
            instructions: "Fix {issue}.".into(),
            ..Default::default()
        };
        assert_eq!(
            render_detail(&d),
            "name:         coder\n\
             source:       project (/w/repo/.fleet/roles/coder.toml)\n\
             program:      claude\n\
             vars:         issue\n\
             spawnable by: any\n\
             manages:      descendants\n\
             instructions (coder.md):\n\
             Fix {issue}.\n"
        );
    }

    #[test]
    fn the_detail_and_snapshot_show_ends_on_done() {
        let mut r = info("watcher", RoleSource::RoleUser);
        let d = RoleDetail {
            role: Some(r.clone()),
            ..Default::default()
        };
        assert!(!render_detail(&d).contains("ends on done"));
        assert_eq!(detail_json(&d)["role"]["spec"]["ends_on_done"], false);
        r.spec.as_mut().unwrap().ends_on_done = true;
        let d = RoleDetail {
            role: Some(r.clone()),
            ..Default::default()
        };
        let want = "manages:      descendants\nends on done: yes (stopped once it reports done or error)\n";
        assert!(render_detail(&d).contains(want), "{}", render_detail(&d));
        assert_eq!(detail_json(&d)["role"]["spec"]["ends_on_done"], true);
        let d = RoleDetail {
            snapshot: Some(RoleSnapshot {
                role: Some(r),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(
            render_snapshot(&d).contains(want),
            "{}",
            render_snapshot(&d)
        );
        assert_eq!(
            detail_json(&d)["snapshot"]["role"]["spec"]["ends_on_done"],
            true
        );
    }

    #[test]
    fn the_detail_and_snapshot_show_models() {
        let mut r = info("coder", RoleSource::RoleUser);
        r.spec.as_mut().unwrap().models = vec!["opus".into(), "sonnet".into()];
        let d = RoleDetail {
            role: Some(r.clone()),
            ..Default::default()
        };
        assert!(
            render_detail(&d)
                .contains("program:      claude\nmodels:       opus (default), sonnet\n"),
            "{}",
            render_detail(&d)
        );
        assert_eq!(
            detail_json(&d)["role"]["spec"]["models"],
            json!(["opus", "sonnet"])
        );
        let d = RoleDetail {
            snapshot: Some(RoleSnapshot {
                role: Some(r),
                model: "sonnet".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(
            render_snapshot(&d).contains("program:      claude\nmodel:        sonnet\n"),
            "{}",
            render_snapshot(&d)
        );
        assert_eq!(detail_json(&d)["snapshot"]["model"], "sonnet");
    }

    #[test]
    fn role_show_prints_manages_project() {
        let mut r = info("lead", RoleSource::RoleUser);
        r.path = "/s/roles/lead.toml".into();
        let s = r.spec.as_mut().unwrap();
        s.spawnable_by = vec!["user".into()];
        s.manages = RoleManages::Project as i32;
        let d = RoleDetail {
            role: Some(r.clone()),
            ..Default::default()
        };
        assert!(
            render_detail(&d).contains("manages:      project\n"),
            "{}",
            render_detail(&d)
        );
        let l = RoleList {
            roles: vec![r],
            ..Default::default()
        };
        assert_eq!(list_json(&l)["roles"][0]["spec"]["manages"], "project");
    }

    #[test]
    fn repository_text_is_escaped() {
        let mut r = info("x\x1b[2Jy", RoleSource::RoleProject);
        r.error = "bad\nfake row".into();
        r.spec.as_mut().unwrap().has_instructions = true;
        let l = RoleList {
            roles: vec![r.clone()],
            ..Default::default()
        };
        let out = render_list(&l, false);
        assert!(!out.contains('\x1b'), "{out:?}");
        assert!(out.contains("x\\u{1b}[2Jy"), "{out:?}");
        assert!(out.contains("error: bad\\nfake row"), "{out:?}");
        let d = RoleDetail {
            role: Some(r),
            instructions: "line 1\n\tline 2 \x07\x1b]0;t\x07".into(),
            ..Default::default()
        };
        let out = render_detail(&d);
        assert!(!out.contains('\x1b') && !out.contains('\x07'), "{out:?}");
        assert!(
            out.ends_with("line 1\n\tline 2 \\u{7}\\u{1b}]0;t\\u{7}\n"),
            "{out:?}"
        );
    }

    #[test]
    fn an_old_daemon_is_named() {
        let e = too_old(Error::Server("empty request".into()));
        assert!(e.to_string().starts_with("the daemon is too old for roles"));
        let e = too_old(Error::Server("other".into()));
        assert_eq!(e.to_string(), "other");
    }
}
