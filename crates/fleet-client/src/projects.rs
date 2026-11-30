//! Which project an agent belongs to (ADR 0140, projects spec §2): one pure
//! rule for the CLI, the GUI and anyone else, over the daemon's
//! `projects.ls` (a `Data` outcome, ADR 0141).
//!
//! 1. Its `project` label, when that names a known project (or a former
//!    name of one). A label naming no known project gives no project.
//! 2. Else the project with a folder holding its cwd.
//! 3. Else the project with a folder holding its repository's main
//!    checkout (`GitInfo.main_checkout`), so worktrees anywhere belong to
//!    their repository's project.
//! 4. Else none (only the GUI's All view shows it).
//!
//! Folders are compared component by component (`/dev/rent` does not hold
//! `/dev/rent-web`). Nothing here expands `~`: the daemon stores folders
//! absolute on its own host, and a client over ssh must not guess the
//! daemon's home.

use std::collections::HashMap;

use fleet_proto::AgentInfo;
use serde::{Deserialize, Serialize};

/// The label holding an agent's project (ADR 0025).
pub const PROJECT_LABEL: &str = "project";
/// The action listing the projects.
pub const LS_ACTION: &str = "projects.ls";

pub type Labels = HashMap<String, String>;

/// One project, as `projects.ls` lists it (the same serde shape as
/// `fleet_workflow::projects::Project`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    /// Absolute on the daemon's host, normalised.
    pub folders: Vec<String>,
    #[serde(default)]
    pub default_folder: Option<String>,
    /// Former names: a `project` label with one still belongs.
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl Project {
    /// Where a new agent in the project starts.
    pub fn start_folder(&self) -> Option<&str> {
        self.default_folder
            .as_deref()
            .or_else(|| self.folders.first().map(String::as_str))
    }

    /// Whether `name` is its name or a former one.
    pub fn answers_to(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|a| a == name)
    }
}

/// `projects.ls`'s JSON document.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub projects: Vec<Project>,
    /// The daemon stamps `project` on the user's spawns itself (ADR 0144):
    /// a client must not stamp after the spawn. Absent from an older
    /// daemon's answer.
    #[serde(default)]
    pub stamps_at_spawn: bool,
}

/// `projects.ls`'s JSON.
pub fn parse_listing(json: &str) -> Result<Listing, String> {
    serde_json::from_str::<Listing>(json)
        .map_err(|e| format!("projects.ls answered something unreadable: {e}"))
}

/// The projects in `projects.ls`'s JSON.
pub fn parse_projects(json: &str) -> Result<Vec<Project>, String> {
    parse_listing(json).map(|l| l.projects)
}

/// The components of an absolute path, `.` and empty ones dropped; `None`
/// for a relative path (or one with `~`) or one with `..` (never guessed:
/// a client cannot resolve it as the node would).
fn components(path: &str) -> Option<Vec<&str>> {
    if !path.starts_with('/') {
        return None;
    }
    let mut out = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Whether `path` is `dir` or inside it, component by component. A
/// relative path, `..` anywhere, or `/` as `dir` is inside nothing.
fn inside(path: &str, dir: &str) -> bool {
    match (components(path), components(dir)) {
        (Some(p), Some(d)) => !d.is_empty() && p.starts_with(&d),
        _ => false,
    }
}

fn holding<'a>(path: &str, projects: &'a [Project]) -> Option<&'a str> {
    if path.is_empty() {
        return None;
    }
    projects
        .iter()
        .find(|p| p.folders.iter().any(|f| inside(path, f)))
        .map(|p| p.name.as_str())
}

/// The project of a folder (rules 2–3): the one holding `dir`, else the
/// one holding `main_checkout` (empty: not in a repository). Used to stamp
/// `project=` on a user's spawn; the daemon's projects workflow has the
/// same rules (`fleet_workflow::projects::project_for_dir`, ADR 0144).
pub fn project_for_dir<'a>(
    dir: &str,
    main_checkout: &str,
    projects: &'a [Project],
) -> Option<&'a str> {
    holding(dir, projects).or_else(|| holding(main_checkout, projects))
}

/// The project an agent with `labels`, working in `cwd` (whose repository's
/// main checkout is `main_checkout`, empty when none), belongs to.
pub fn project_of<'a>(
    labels: &Labels,
    cwd: &str,
    main_checkout: &str,
    projects: &'a [Project],
) -> Option<&'a str> {
    if let Some(label) = labels.get(PROJECT_LABEL) {
        return projects
            .iter()
            .find(|p| p.answers_to(label))
            .map(|p| p.name.as_str());
    }
    project_for_dir(cwd, main_checkout, projects)
}

/// [`project_of`] for an agent as the daemon lists it.
pub fn project_of_agent<'a>(agent: &AgentInfo, projects: &'a [Project]) -> Option<&'a str> {
    let main = agent.git.as_ref().map_or("", |g| g.main_checkout.as_str());
    project_of(&agent.labels, &agent.cwd, main, projects)
}

/// Whether the user's spawn `agent` (as the daemon lists it) needs
/// `project=` stamped, and which (ADR 0140): only an agent with no
/// `project` label (none given, none from its role) and no `fleet.parent`
/// (the daemon's view of a user spawn; an agent's child inherits its
/// parent's project instead), placed by `real_cwd` (its cwd as a real
/// path, when the client can resolve one; else its cwd) or its
/// repository's main checkout. The CLI and the GUI both decide with this.
///
/// The clients' stamping after the spawn is the fallback for an older
/// daemon: a daemon with the workflows' spawn hook (ADR 0144) stamps
/// `project` itself before the agent starts and says so in `projects.ls`
/// ([`Listing::stamps_at_spawn`]); a client then does not stamp at all.
/// `real_cwd` should be resolved as that daemon would: the cwd's real
/// path when it exists, else the cwd as listed.
pub fn stamp_for<'a>(
    agent: &AgentInfo,
    real_cwd: &str,
    projects: &'a [Project],
) -> Option<&'a str> {
    if agent.labels.contains_key(PROJECT_LABEL)
        || agent.labels.contains_key(crate::tree::PARENT_LABEL)
    {
        return None;
    }
    let main = agent.git.as_ref().map_or("", |g| g.main_checkout.as_str());
    project_for_dir(real_cwd, main, projects)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, folders: &[&str]) -> Project {
        Project {
            name: name.into(),
            folders: folders.iter().map(|f| (*f).to_string()).collect(),
            default_folder: None,
            aliases: Vec::new(),
        }
    }

    fn projects() -> Vec<Project> {
        vec![
            project("rent", &["/dev/rent"]),
            Project {
                aliases: vec!["rentweb".into()],
                ..project("rent-web", &["/dev/rent-web", "/dev/rent-api/"])
            },
            project("fleetd", &["/dev/fleetd"]),
        ]
    }

    fn labels(kv: &[(&str, &str)]) -> Labels {
        kv.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn label_wins() {
        let ps = projects();
        let l = labels(&[("project", "fleetd")]);
        assert_eq!(project_of(&l, "/dev/rent/src", "", &ps), Some("fleetd"));
    }

    #[test]
    fn alias_label() {
        let ps = projects();
        let l = labels(&[("project", "rentweb")]);
        assert_eq!(project_of(&l, "/elsewhere", "", &ps), Some("rent-web"));
    }

    #[test]
    fn unknown_label_gives_none() {
        let ps = projects();
        let l = labels(&[("project", "gone")]);
        // Not placed by its folder either: the label says it is elsewhere.
        assert_eq!(project_of(&l, "/dev/rent", "", &ps), None);
        assert_eq!(project_of(&l, "/dev/rent", "", &[]), None);
    }

    #[test]
    fn component_wise_prefix() {
        let ps = projects();
        let none = Labels::new();
        assert_eq!(
            project_of(&none, "/dev/rent-web/x", "", &ps),
            Some("rent-web")
        );
        assert_eq!(
            project_of(&none, "/dev/rent-web", "", &ps),
            Some("rent-web")
        );
        assert_eq!(project_of(&none, "/dev/rent", "", &ps), Some("rent"));
        assert_eq!(project_of(&none, "/dev/rent/", "", &ps), Some("rent"));
        assert_eq!(project_of(&none, "/dev/rentals", "", &ps), None);
        // A folder stored with a trailing `/` still matches.
        assert_eq!(
            project_of(&none, "/dev/rent-api/a", "", &ps),
            Some("rent-web")
        );
        assert_eq!(
            project_of(&none, "/dev", "", &ps),
            None,
            "a parent is not inside"
        );
    }

    #[test]
    fn worktree_by_main_checkout() {
        let ps = projects();
        let none = Labels::new();
        assert_eq!(
            project_of(&none, "/tmp/fleetd-wt/issue-1/src", "/dev/fleetd", &ps),
            Some("fleetd")
        );
        // The cwd comes first.
        assert_eq!(
            project_of(&none, "/dev/rent/sub", "/dev/fleetd", &ps),
            Some("rent")
        );
        assert_eq!(
            project_for_dir("/tmp/wt", "/dev/rent-web", &ps),
            Some("rent-web")
        );
    }

    #[test]
    fn no_match_is_none() {
        let ps = projects();
        let none = Labels::new();
        assert_eq!(project_of(&none, "/other", "/also/other", &ps), None);
        assert_eq!(project_of(&none, "", "", &ps), None);
        // Never expands `~` (the daemon's home is not the client's).
        assert_eq!(project_of(&none, "~/dev/rent", "", &ps), None);
        assert_eq!(project_of(&none, "dev/rent", "", &ps), None);
        let tilde = vec![project("t", &["~/dev"])];
        assert_eq!(project_of(&none, "~/dev", "", &tilde), None);
        assert_eq!(project_of(&none, "/x", "", &[project("e", &[""])]), None);
        assert_eq!(project_of(&none, "/x", "", &[project("e", &["/"])]), None);
    }

    #[test]
    fn dot_dot_is_never_resolved() {
        let ps = projects();
        let none = Labels::new();
        // `/dev/rent/../fleetd` is fleetd's folder, not rent's: a string
        // prefix would say rent.
        assert_eq!(project_of(&none, "/dev/rent/../fleetd", "", &ps), None);
        assert_eq!(project_for_dir("/dev/rent/..", "", &ps), None);
        assert_eq!(
            project_of(&none, "/dev/./rent//src/", "", &ps),
            Some("rent")
        );
    }

    #[test]
    fn from_an_agent_info() {
        let ps = projects();
        let a = AgentInfo {
            cwd: "/tmp/wt".into(),
            git: Some(fleet_proto::GitInfo {
                main_checkout: "/dev/fleetd".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(project_of_agent(&a, &ps), Some("fleetd"));
        let bare = AgentInfo {
            cwd: "/dev/rent".into(),
            ..Default::default()
        };
        assert_eq!(project_of_agent(&bare, &ps), Some("rent"));
    }

    #[test]
    fn stamps_only_unlabelled_user_spawns() {
        let ps = projects();
        let mut a = AgentInfo {
            cwd: "/link/rent".into(),
            ..Default::default()
        };
        assert_eq!(stamp_for(&a, "/dev/rent", &ps), Some("rent"));
        assert_eq!(stamp_for(&a, "/elsewhere", &ps), None);
        a.git = Some(fleet_proto::GitInfo {
            main_checkout: "/dev/fleetd".into(),
            ..Default::default()
        });
        assert_eq!(stamp_for(&a, "/tmp/wt", &ps), Some("fleetd"));
        let mut labelled = a.clone();
        labelled.labels.insert("project".into(), "x".into());
        assert_eq!(stamp_for(&labelled, "/dev/rent", &ps), None);
        let mut child = a;
        child.labels.insert("fleet.parent".into(), "3".into());
        assert_eq!(stamp_for(&child, "/dev/rent", &ps), None);
    }

    #[test]
    fn parses_the_ls_document() {
        let json = r#"{"projects":[
            {"name":"a","folders":["/a"],"default_folder":null,"aliases":[]},
            {"name":"b","folders":["/b","/c"],"default_folder":"/c","aliases":["old"],"later":1},
            {"name":"c","folders":["/d"]}
        ]}"#;
        let ps = parse_projects(json).unwrap();
        assert_eq!(ps.len(), 3);
        assert_eq!(ps[1].start_folder(), Some("/c"));
        assert_eq!(ps[0].start_folder(), Some("/a"));
        assert!(ps[1].answers_to("old"));
        assert_eq!(ps[2].default_folder, None);
        assert!(parse_projects("{}").is_err());
        assert!(parse_projects("nope").is_err());
    }

    #[test]
    fn a_listing_says_whether_the_daemon_stamps() {
        let new = r#"{"projects":[],"stamps_at_spawn":true}"#;
        assert!(parse_listing(new).unwrap().stamps_at_spawn);
        let old = r#"{"projects":[{"name":"a","folders":["/a"]}]}"#;
        let l = parse_listing(old).unwrap();
        assert!(!l.stamps_at_spawn);
        assert_eq!(parse_projects(old).unwrap(), l.projects);
    }
}
