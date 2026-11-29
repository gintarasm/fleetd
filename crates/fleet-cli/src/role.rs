//! `fleet role` (ADR 0130, 0131; the M4b spec §4): list the roles the
//! daemon sees and show one. The daemon resolves roles; this only sends the
//! folder project roles are looked up from (`--cwd`, else the shell's
//! cwd). Exit codes: 0 ok (load errors are data), 1 unknown role, 2 usage
//! or other error, 3 forbidden.

use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Args as ClapArgs, Subcommand};
use fleet_client::{Connection, Error, Result};
use fleet_proto::{
    ListRoles, RoleDetail, RoleInfo, RoleList, RoleManages, RoleSource, RoleSpec, ShowRole,
    request, response, show_role,
};
use serde_json::{Value, json};

#[derive(ClapArgs, Debug)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List the roles: user, project, built-in and preset
    #[command(alias = "ls")]
    List {
        /// Look up project roles from this folder (default: the current one)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Print JSON (the daemon's RoleList)
        #[arg(long)]
        json: bool,
    },
    /// Show a role's definition and instructions
    Show {
        /// The role's name
        name: String,
        /// Look up project roles from this folder (default: the current one)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

/// Runs `fleet role`; the exit code.
pub fn run(client: &mut Connection, args: Args) -> Result<u8> {
    let outcome =
        match args.cmd {
            Cmd::List { cwd, json } => from_dir(cwd).and_then(|dir| list(client, dir)).map(|l| {
                if json {
                    println!("{}", list_json(&l));
                } else {
                    print!("{}", render_list(&l, std::io::stdout().is_terminal()));
                }
                0
            }),
            Cmd::Show { name, cwd, json } => from_dir(cwd)
                .and_then(|dir| show(client, name, dir))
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
        // Exit 3, from `main`.
        Err(e) if e.is_forbidden() => Err(e),
        Err(Error::Server(m)) if m.starts_with("unknown role ") => {
            eprintln!("fleet: {m}");
            Ok(1)
        }
        Err(e) => {
            eprintln!("fleet: {e}");
            Ok(2)
        }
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

fn source_name(s: i32) -> &'static str {
    match RoleSource::try_from(s) {
        Ok(RoleSource::RoleUser) => "user",
        Ok(RoleSource::RoleProject) => "project",
        Ok(RoleSource::RoleBuiltin) => "built-in",
        Ok(RoleSource::RolePreset) => "preset",
        _ => "",
    }
}

fn manages_name(m: i32) -> &'static str {
    match RoleManages::try_from(m) {
        Ok(RoleManages::Fleet) => "fleet",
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
                source_name(r.source).to_owned(),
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
        source_name(info.source).to_owned()
    } else {
        format!("{} ({})", source_name(info.source), info.path)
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

/// One line of repository-controlled text, safe to print: every control
/// character escaped (a role file must not move the cursor, clear the
/// screen or forge a line of the table).
fn cell(s: &str) -> String {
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
    })
}

fn info_json(r: &RoleInfo) -> Value {
    json!({
        "spec": spec_json(r.spec.as_ref().unwrap_or(&RoleSpec::default())),
        "source": source_name(r.source),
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
    json!({
        "role": info_json(d.role.as_ref().unwrap_or(&RoleInfo::default())),
        "instructions": d.instructions,
    })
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
