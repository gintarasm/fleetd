//! `fleet project ls|new|edit|rm` over the `projects` workflow's actions,
//! the `--project` filter of `ls` and `tree`, and the `project` label
//! stamped on the user's spawns (ADR 0140, projects spec §2–§3).
//!
//! Exit codes as `fleet action`: 0 ok, 2 usage or other error, 3
//! forbidden.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::{Args as ClapArgs, Subcommand};
use fleet_client::names::NAME_LABEL;
use fleet_client::projects::{
    LS_ACTION, PROJECT_LABEL, Project, parse_listing, parse_projects, project_of_agent, stamp_for,
};
use fleet_client::tree::PARENT_LABEL;
use fleet_client::{Connection, Error, Result};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    AgentInfo, ListAgents, ParamValue, RunAction, SetLabels, StringList, request, response,
};

use crate::action::absolute;

#[derive(ClapArgs, Debug)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List the projects
    Ls {
        /// Print `projects.ls`'s JSON document
        #[arg(long)]
        json: bool,
    },
    /// Make a project of one or more folders (absolute, relative or ~/…;
    /// `~` is the daemon's home)
    New {
        name: String,
        #[arg(required = true)]
        folders: Vec<String>,
        /// Where new agents start: one of the folders (default: the first)
        #[arg(long = "default", value_name = "FOLDER")]
        default_folder: Option<String>,
    },
    /// Change a project's folders, default folder or name (the old name
    /// keeps working for agents labelled with it)
    Edit {
        name: String,
        /// The new folders, replacing the old (repeatable)
        #[arg(long = "folder", value_name = "FOLDER")]
        folders: Vec<String>,
        /// The default folder; "" for none
        #[arg(long = "default", value_name = "FOLDER")]
        default_folder: Option<String>,
        /// A new name
        #[arg(long = "rename", value_name = "NAME")]
        rename_to: Option<String>,
    },
    /// Delete a project (its agents and files are not touched)
    #[command(alias = "delete")]
    Rm { name: String },
}

fn string(v: &str) -> ParamValue {
    ParamValue {
        value: Some(Value::String(v.to_owned())),
    }
}

/// A folder as the daemon should get it: `~…` and absolute ones as given
/// (the daemon expands `~` with its own home), a relative one made
/// absolute against this shell's folder.
fn folder_param(cwd: &Path, f: &str) -> String {
    if f.starts_with('~') || f.starts_with('/') || f.is_empty() {
        f.to_owned()
    } else {
        absolute(cwd, f)
    }
}

fn folders_param(cwd: &Path, folders: &[String]) -> ParamValue {
    ParamValue {
        value: Some(Value::List(StringList {
            items: folders.iter().map(|f| folder_param(cwd, f)).collect(),
        })),
    }
}

/// Runs `projects.<action>`; its outcome.
fn call(
    client: &mut Connection,
    action: &str,
    params: HashMap<String, ParamValue>,
) -> Result<Outcome> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let req = RunAction {
        name: format!("projects.{action}"),
        params,
        cwd: cwd.to_string_lossy().into_owned(),
    };
    match client.call(request::Kind::RunAction(Box::new(req))) {
        Ok(response::Kind::ActionResult(r)) => r
            .outcome
            .ok_or_else(|| Error::Protocol("an action result without an outcome".into())),
        Ok(_) => Err(Error::Protocol("unexpected reply to run action".into())),
        Err(Error::Server(m)) if m == "empty request" || m.starts_with("no action ") => Err(
            Error::Server("the daemon is too old for projects (no projects workflow)".into()),
        ),
        Err(e) => Err(e),
    }
}

/// `projects.ls`'s JSON document.
fn ls_json(client: &mut Connection) -> Result<String> {
    match call(client, "ls", HashMap::new())? {
        Outcome::Data(d) => Ok(d.json),
        _ => Err(Error::Protocol(format!("{LS_ACTION} answered no data"))),
    }
}

/// The daemon's projects.
pub fn fetch(client: &mut Connection) -> Result<Vec<Project>> {
    parse_projects(&ls_json(client)?).map_err(Error::Protocol)
}

/// The agents of `agents` in project `name` (or a former name of it), by
/// `project_of`; `Err` when there is no such project.
pub fn filter(
    client: &mut Connection,
    agents: Vec<AgentInfo>,
    name: &str,
) -> Result<Vec<AgentInfo>> {
    let projects = fetch(client)?;
    let Some(p) = projects.iter().find(|p| p.answers_to(name)) else {
        return Err(Error::Server(format!(
            "no project {name:?} (see `fleet project ls`)"
        )));
    };
    let name = p.name.clone();
    Ok(agents
        .into_iter()
        .filter(|a| project_of_agent(a, &projects) == Some(name.as_str()))
        .collect())
}

/// An agent's listed cwd as the daemon's spawn hook compares it (ADR
/// 0144): its real path when it exists, else as listed, so `..` or a
/// relative path is in no project (never resolved by name).
pub fn daemon_dir(cwd: &str) -> String {
    std::fs::canonicalize(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| cwd.to_owned())
}

/// `path` as the node will run in it: its real path when it exists
/// (symlinks and `..` resolved by the filesystem, as the process's cwd
/// will be), else absolute with `.` and `..` resolved by name. `fleet`
/// talks to the daemon on this host (a unix socket), so this is the node's
/// filesystem.
pub fn real_dir(here: &Path, path: &Path) -> PathBuf {
    let joined = here.join(path);
    std::fs::canonicalize(&joined)
        .unwrap_or_else(|_| PathBuf::from(absolute(here, &joined.to_string_lossy())))
}

/// Puts `project=<name>` on an agent the **user** just started (the
/// daemon's view: no `fleet.parent`, so a root shell's `fleet` counts as
/// the user, as ADR 0072 has it), when it has no `project` label (none
/// given, none from its role) and the node places its cwd, or its
/// repository's main checkout, in a project. An agent's child has a
/// parent and inherits its project instead.
///
/// After the spawn, so the folder is the one the daemon resolved (a
/// role's own `cwd`, a new worktree) and the main checkout the node's
/// `GitInfo`. Best effort: an old daemon or no projects labels nothing,
/// and a failed label is a warning (an unlabelled agent is still placed
/// by its folder).
///
/// The fallback for an older daemon only: a daemon with the workflows'
/// spawn hook (ADR 0144) stamps `project` itself before the agent starts
/// and says so in `projects.ls` (`stamps_at_spawn`); then this does
/// nothing, so the two can never disagree.
pub fn stamp_spawned(client: &mut Connection, agent: &AgentInfo) {
    if agent.labels.contains_key(PROJECT_LABEL) || agent.labels.contains_key(PARENT_LABEL) {
        return;
    }
    let Ok(listing) = ls_json(client).and_then(|j| parse_listing(&j).map_err(Error::Protocol))
    else {
        return;
    };
    if listing.stamps_at_spawn || listing.projects.is_empty() {
        return;
    }
    let projects = listing.projects;
    let selector = agent
        .labels
        .get(NAME_LABEL)
        .map(|n| HashMap::from([(NAME_LABEL.to_owned(), n.clone())]))
        .unwrap_or_default();
    let listed = match client.call(request::Kind::List(ListAgents { selector })) {
        Ok(response::Kind::Agents(l)) => l.agents.into_iter().find(|a| a.id == agent.id),
        _ => None,
    };
    let info = listed.as_ref().unwrap_or(agent);
    let cwd = daemon_dir(&info.cwd);
    let Some(project) = stamp_for(info, &cwd, &projects) else {
        return;
    };
    let req = SetLabels {
        agent_id: agent.id,
        set: HashMap::from([(PROJECT_LABEL.to_owned(), project.to_owned())]),
        remove: Vec::new(),
    };
    if let Err(e) = client.call(request::Kind::SetLabels(req)) {
        eprintln!(
            "fleet: could not label agent {} project={project}: {e}",
            agent.id
        );
    }
}

/// Runs `fleet project`; the exit code.
pub fn run(client: &mut Connection, args: Args) -> Result<u8> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let outcome = match args.cmd {
        Cmd::Ls { json } => ls_json(client).and_then(|doc| {
            if json {
                println!("{}", doc.trim_end());
            } else {
                print!(
                    "{}",
                    render_list(&parse_projects(&doc).map_err(Error::Protocol)?)
                );
            }
            Ok(0)
        }),
        Cmd::New {
            name,
            folders,
            default_folder,
        } => {
            let mut params = HashMap::from([
                ("name".to_owned(), string(&name)),
                ("folders".to_owned(), folders_param(&cwd, &folders)),
            ]);
            if let Some(d) = default_folder {
                params.insert("default_folder".into(), string(&folder_param(&cwd, &d)));
            }
            call(client, "new", params).map(print_done)
        }
        Cmd::Edit {
            name,
            folders,
            default_folder,
            rename_to,
        } => {
            let mut params = HashMap::from([("name".to_owned(), string(&name))]);
            if !folders.is_empty() {
                params.insert("folders".into(), folders_param(&cwd, &folders));
            }
            if let Some(d) = default_folder {
                params.insert("default_folder".into(), string(&folder_param(&cwd, &d)));
            }
            if let Some(r) = rename_to {
                params.insert("rename_to".into(), string(&r));
            }
            call(client, "edit", params).map(print_done)
        }
        Cmd::Rm { name } => call(
            client,
            "delete",
            HashMap::from([("name".to_owned(), string(&name))]),
        )
        .map(print_done),
    };
    match outcome {
        Ok(code) => Ok(code),
        // Exit 3, from `main`.
        Err(e) if e.is_forbidden() => Err(e),
        Err(e) => {
            eprintln!("fleet: {e}");
            Ok(2)
        }
    }
}

fn print_done(o: Outcome) -> u8 {
    match o {
        Outcome::Done(d) => {
            if !d.message.is_empty() {
                println!("{}", d.message);
            }
            0
        }
        Outcome::Refused(r) => {
            eprintln!("fleet: refused: {}", r.reason);
            1
        }
        _ => 0,
    }
}

/// `ls`: one row per project.
fn render_list(projects: &[Project]) -> String {
    let rows: Vec<[String; 4]> = std::iter::once([
        "NAME".to_string(),
        "FOLDERS".into(),
        "DEFAULT".into(),
        "FORMERLY".into(),
    ])
    .chain(projects.iter().map(|p| {
        let dash = |s: String| if s.is_empty() { "-".to_owned() } else { s };
        [
            p.name.clone(),
            p.folders.join(","),
            dash(p.default_folder.clone().unwrap_or_default()),
            dash(p.aliases.join(",")),
        ]
    }))
    .collect();
    let width = |c: usize| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    let mut out = String::new();
    for r in &rows {
        let line = format!("{:<w0$}  {:<w1$}  {:<w2$}  {}", r[0], r[1], r[2], r[3]);
        let _ = writeln!(out, "{}", line.trim_end());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_resolves_a_cwd_as_the_daemon_does() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap();
        let link = real.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(daemon_dir(&link.to_string_lossy()), real.to_string_lossy());
        // Missing: as listed, never resolved by name, so `..` and a
        // relative cwd stay in no project, as on the daemon.
        let gone = format!("{}/gone/../x", real.display());
        assert_eq!(daemon_dir(&gone), gone);
        let ps = vec![Project {
            name: "p".into(),
            folders: vec![real.to_string_lossy().into_owned()],
            default_folder: None,
            aliases: vec![],
        }];
        let at = |cwd: &str| {
            let a = AgentInfo {
                cwd: cwd.into(),
                ..Default::default()
            };
            stamp_for(&a, &daemon_dir(cwd), &ps).map(str::to_owned)
        };
        assert_eq!(at(&gone), None);
        assert_eq!(at("rel/x"), None);
        assert_eq!(at(&link.to_string_lossy()), Some("p".into()));
    }

    #[test]
    fn folders_keep_tilde_and_absolutes_and_resolve_relatives() {
        let cwd = Path::new("/home/u/dev");
        assert_eq!(folder_param(cwd, "~/x"), "~/x");
        assert_eq!(folder_param(cwd, "/abs/x"), "/abs/x");
        assert_eq!(folder_param(cwd, "rent"), "/home/u/dev/rent");
        assert_eq!(folder_param(cwd, "../rent"), "/home/u/rent");
        assert_eq!(folder_param(cwd, ""), "");
    }

    #[test]
    fn the_list_renders_aligned() {
        let ps = vec![
            Project {
                name: "fleetd".into(),
                folders: vec!["/d/fleetd".into()],
                default_folder: None,
                aliases: vec![],
            },
            Project {
                name: "rent".into(),
                folders: vec!["/d/a".into(), "/d/b".into()],
                default_folder: Some("/d/b".into()),
                aliases: vec!["rent-web".into()],
            },
        ];
        assert_eq!(
            render_list(&ps),
            "NAME    FOLDERS    DEFAULT  FORMERLY\n\
             fleetd  /d/fleetd  -        -\n\
             rent    /d/a,/d/b  /d/b     rent-web\n"
        );
    }
}
