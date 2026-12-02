//! Sidebar grouping of agents (ADR 0025: group by `project` label, else
//! cwd; or by git repository, ADR 0085), and its filter and collapsed
//! groups (issue #40, ADR 0060).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use fleet_client::names::{NAME_LABEL, name_of};
use fleet_proto::{AgentInfo, AgentState};
use serde::{Deserialize, Serialize};

use super::finished::{FinishedList, FinishedPrefs, Folds};
use super::git;

use super::session::AgentRow;
use super::sidebar_tree::{RowLayout, arrange_except};
use super::status::AgentStatus;

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: String,
    pub agents: Vec<AgentRow>,
}

/// The agent exited or is lost: what Restart, Remove and Clear exited
/// act on.
pub fn ended(row: &AgentRow) -> bool {
    matches!(row.info.state(), AgentState::Exited | AgentState::Lost)
}

/// `cwd` with the home directory shown as `~`.
pub fn tilde(cwd: &str, home: &Path) -> String {
    match Path::new(cwd).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => cwd.to_string(),
    }
}

/// The program's file name (`/bin/sh` shows as `sh`).
pub fn program_name(program: &str) -> String {
    Path::new(program)
        .file_name()
        .map_or_else(|| program.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// The agent's main text (ADR 0052): its name, else its program.
pub fn display_name(info: &AgentInfo) -> String {
    name_of(info).map_or_else(|| program_name(&info.program), str::to_owned)
}

/// The agent's secondary text: `program · id`.
pub fn program_and_id(info: &AgentInfo) -> String {
    format!("{} · {}", program_name(&info.program), info.id)
}

/// The labels a row shows as chips, by key: all but the name, `project`
/// (the group title) and the core's `fleet.*`.
pub fn label_chips(info: &AgentInfo) -> Vec<(String, String)> {
    let mut chips: Vec<(String, String)> = info
        .labels
        .iter()
        .filter(|(k, _)| {
            k.as_str() != NAME_LABEL && k.as_str() != "project" && !k.starts_with("fleet.")
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    chips.sort();
    chips
}

/// What the sidebar groups agents by (ADR 0085).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBy {
    /// The `project` label, else the cwd (ADR 0025).
    #[default]
    Folder,
    /// The git repository the cwd is in (all its worktrees together);
    /// agents in none group as by folder.
    Repo,
}

impl GroupBy {
    pub const ALL: [GroupBy; 2] = [GroupBy::Folder, GroupBy::Repo];

    /// Its menu title.
    pub fn title(self) -> &'static str {
        match self {
            GroupBy::Folder => "Group by Folder",
            GroupBy::Repo => "Group by Repository",
        }
    }
}

fn title_of(row: &AgentRow, home: &Path, by: GroupBy) -> String {
    if by == GroupBy::Repo
        && let Some(repo) = git::repo_name(&row.info)
    {
        return repo.to_owned();
    }
    match row.info.labels.get("project") {
        Some(p) if !p.is_empty() => p.clone(),
        _ => tilde(&row.info.cwd, home),
    }
}

/// Groups by folder ([`group_agents_by`]).
pub fn group_agents(rows: &[AgentRow], home: &Path) -> Vec<Group> {
    group_agents_by(rows, home, GroupBy::Folder)
}

/// Groups sorted by title; within a group running agents first, then newest first.
pub fn group_agents_by(rows: &[AgentRow], home: &Path, by: GroupBy) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for row in rows {
        let title = title_of(row, home, by);
        match groups.iter_mut().find(|g| g.title == title) {
            Some(g) => g.agents.push(row.clone()),
            None => groups.push(Group {
                title,
                agents: vec![row.clone()],
            }),
        }
    }
    groups.sort_by(|a, b| a.title.cmp(&b.title));
    for g in &mut groups {
        g.agents.sort_by_key(|r| {
            (
                r.info.state() != AgentState::Running,
                std::cmp::Reverse(r.info.created_unix_ms),
            )
        });
    }
    groups
}

/// The sidebar's status filter (issue #40), over ADR 0042's statuses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatusFilter {
    #[default]
    All,
    /// Agents whose status is needs you (never a shell).
    NeedsYou,
    /// Running agents and shells, whatever their status.
    Running,
    /// Exited or lost: done and failed.
    Exited,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 4] = [
        StatusFilter::All,
        StatusFilter::NeedsYou,
        StatusFilter::Running,
        StatusFilter::Exited,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::All => "All",
            StatusFilter::NeedsYou => "Needs you",
            StatusFilter::Running => "Running",
            StatusFilter::Exited => "Exited",
        }
    }

    /// Whether `row`, with `status` (`None` for a shell), passes.
    pub fn matches(self, row: &AgentRow, status: Option<AgentStatus>) -> bool {
        match self {
            StatusFilter::All => true,
            StatusFilter::NeedsYou => status == Some(AgentStatus::NeedsYou),
            StatusFilter::Running => row.info.state() == AgentState::Running,
            StatusFilter::Exited => ended(row),
        }
    }
}

/// What the sidebar shows: typed text and a status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub query: String,
    pub status: StatusFilter,
}

impl Filter {
    /// Anything is filtered out.
    pub fn is_active(&self) -> bool {
        self.has_query() || self.status != StatusFilter::All
    }

    fn has_query(&self) -> bool {
        !self.query.trim().is_empty()
    }
}

/// Whether every word of `query` (ignoring case) is in the row's `name`
/// (as the row shows it), its program, its cwd (as stored or with `~`),
/// its git repository, worktree or branch (ADR 0085), or a label
/// (`key=value`), or is its id. An empty query matches
/// everything. The one match the sidebar filter, the command palette and
/// the agent switcher share (ADR 0052).
pub fn query_matches(query: &str, row: &AgentRow, name: &str, home: &Path) -> bool {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return true;
    }
    let mut hay = vec![
        name.to_owned(),
        program_name(&row.info.program),
        row.info.cwd.clone(),
        tilde(&row.info.cwd, home),
    ];
    hay.extend(git::search_terms(&row.info));
    hay.extend(row.info.labels.iter().map(|(k, v)| format!("{k}={v}")));
    let hay: Vec<String> = hay.iter().map(|h| h.to_lowercase()).collect();
    let id = row.info.id.to_string();
    // `role:<name>` (a role chip, or typed) is the agent's role exactly
    // (ADR 0135): `role:coder` is not `coder-copy`.
    let role = super::roles::role_of(&row.info).map(str::to_lowercase);
    words.iter().all(|w| match w.strip_prefix("role:") {
        Some(name) => role.as_deref() == Some(name),
        None => *w == id || hay.iter().any(|h| h.contains(w.as_str())),
    })
}

/// A sidebar section: its agents that pass the filter, or none drawn
/// while it is collapsed.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarGroup {
    pub title: String,
    /// Drawn collapsed: `agents` is empty and the header shows `count`.
    pub collapsed: bool,
    /// How many of its agents pass the filter.
    pub count: usize,
    /// The rows to draw, children after their parent (ADR 0074).
    pub agents: Vec<AgentRow>,
    /// How each of `agents` sits in the tree.
    pub layout: Vec<RowLayout>,
    /// The agents folded out of the tree (ADR 0193); empty while a filter
    /// is set or the group is collapsed.
    pub finished: FinishedList,
    /// Its Finished list is open.
    pub finished_open: bool,
}

/// What decides which agents fold into a group's Finished list (ADR 0193).
#[derive(Clone, Copy)]
pub struct Finishing<'a> {
    pub prefs: FinishedPrefs,
    /// Failed or unreported agents the user dismissed.
    pub dismissed: &'a BTreeSet<u64>,
    /// The groups whose Finished list is open, by title.
    pub open: &'a BTreeSet<String>,
    pub now_ms: i64,
    /// Every agent shown (all groups): folds and owners span groups.
    pub all: &'a [AgentRow],
}

impl Finishing<'_> {
    /// Nothing folds: every agent keeps its row.
    pub fn off() -> Finishing<'static> {
        static NONE_IDS: BTreeSet<u64> = BTreeSet::new();
        static NONE_TITLES: BTreeSet<String> = BTreeSet::new();
        Finishing {
            prefs: FinishedPrefs {
                fold: false,
                keep_failed: true,
            },
            dismissed: &NONE_IDS,
            open: &NONE_TITLES,
            now_ms: 0,
            all: &[],
        }
    }
}

/// [`group_agents`] narrowed by `filter`: groups with no agent passing it
/// are left out. Groups titled in `collapsed` draw collapsed, except while
/// text is typed (to show what matched; `collapsed` is not changed).
/// `name` is the name the row shows. Within a group, agents nest under
/// their parent and a filter keeps the ancestors of what passes it;
/// `disclosure` is what the user opened or closed (ADR 0074).
pub fn sidebar_groups(
    rows: &[AgentRow],
    home: &Path,
    filter: &Filter,
    name: &dyn Fn(&AgentRow) -> String,
    statuses: &HashMap<u64, AgentStatus>,
    collapsed: &BTreeSet<String>,
    disclosure: &HashMap<u64, bool>,
) -> Vec<SidebarGroup> {
    narrow_groups(
        group_agents(rows, home),
        home,
        filter,
        name,
        statuses,
        collapsed,
        disclosure,
        Finishing::off(),
    )
}

/// [`sidebar_groups`] for `groups` already made, as
/// [`group_agents_by`] groups by folder or repository (ADR 0085). Without
/// a filter, finished agents fold into each group's Finished list as
/// `finishing` says (ADR 0193); a filter shows every match in the tree.
#[allow(clippy::too_many_arguments)]
pub fn narrow_groups(
    groups: Vec<Group>,
    home: &Path,
    filter: &Filter,
    name: &dyn Fn(&AgentRow) -> String,
    statuses: &HashMap<u64, AgentStatus>,
    collapsed: &BTreeSet<String>,
    disclosure: &HashMap<u64, bool>,
    finishing: Finishing<'_>,
) -> Vec<SidebarGroup> {
    // What folds is decided over every agent shown, and a top entry goes
    // to its owner's group (ADR 0193), so a worktree child's finish is
    // listed under its supervisor's group.
    let folds = if filter.is_active() {
        Folds::with(&[], Default::default())
    } else {
        Folds::of(
            finishing.all,
            &|id| finishing.dismissed.contains(&id),
            finishing.prefs,
        )
    };
    let group_of: HashMap<u64, usize> = if folds.gone.is_empty() {
        HashMap::new()
    } else {
        groups
            .iter()
            .enumerate()
            .flat_map(|(i, g)| g.agents.iter().map(move |r| (r.info.id, i)))
            .collect()
    };
    let home_of = |top: u64| {
        folds
            .owner(top)
            .and_then(|o| group_of.get(&o))
            .or_else(|| group_of.get(&top))
            .copied()
    };
    groups
        .into_iter()
        .enumerate()
        .filter_map(|(i, g)| {
            let passes = |r: &AgentRow| {
                filter.status.matches(r, statuses.get(&r.info.id).copied())
                    && query_matches(&filter.query, r, &name(r), home)
            };
            let count = g.agents.iter().filter(|r| passes(r)).count();
            let is_collapsed = collapsed.contains(&g.title) && !filter.has_query();
            let (agents, layout) = arrange_except(
                &g.agents,
                &folds.gone,
                &passes,
                filter.is_active(),
                disclosure,
                statuses,
            );
            if agents.is_empty() && filter.is_active() {
                return None;
            }
            let open = finishing.open.contains(&g.title);
            let finished = if is_collapsed {
                FinishedList::default()
            } else {
                folds.list(
                    &|top| home_of(top) == Some(i),
                    finishing.now_ms,
                    disclosure,
                    open,
                )
            };
            // Everything folded away to other groups' lists: nothing left.
            if agents.is_empty()
                && finished.count == 0
                && !g.agents.is_empty()
                && g.agents.iter().all(|r| folds.gone.contains(&r.info.id))
            {
                return None;
            }
            Some(SidebarGroup {
                count,
                agents: if is_collapsed { Vec::new() } else { agents },
                layout: if is_collapsed { Vec::new() } else { layout },
                collapsed: is_collapsed,
                finished_open: open,
                finished,
                title: g.title,
            })
        })
        .collect()
}

/// Collapses `title`, or expands it if collapsed.
pub fn toggle_collapsed(collapsed: &mut BTreeSet<String>, title: &str) {
    if !collapsed.remove(title) {
        collapsed.insert(title.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::AgentInfo;
    use std::collections::HashMap;

    fn row(id: u64, cwd: &str, project: Option<&str>, state: AgentState, created: i64) -> AgentRow {
        let mut info = AgentInfo {
            id,
            cwd: cwd.into(),
            created_unix_ms: created,
            ..Default::default()
        };
        info.set_state(state);
        if let Some(p) = project {
            info.labels.insert("project".into(), p.into());
        }
        AgentRow {
            info,
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    #[test]
    fn groups_by_project_label_then_cwd_with_tilde() {
        let home = Path::new("/Users/me");
        let rows = [
            row(1, "/Users/me/code/a", Some("zeta"), AgentState::Running, 1),
            row(2, "/Users/me/code/b", Some("zeta"), AgentState::Running, 2),
            row(3, "/Users/me/code/c", None, AgentState::Running, 3),
            row(4, "/Users/me", None, AgentState::Running, 4),
            row(5, "/srv/x", None, AgentState::Running, 5),
        ];
        let g = group_agents(&rows, home);
        let titles: Vec<&str> = g.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, vec!["/srv/x", "zeta", "~", "~/code/c"]);
        assert_eq!(g[1].agents.len(), 2);
    }

    #[test]
    fn running_sort_before_exited() {
        let home = Path::new("/h");
        let rows = [
            row(1, "/w", None, AgentState::Exited, 100),
            row(2, "/w", None, AgentState::Running, 10),
            row(3, "/w", None, AgentState::Running, 20),
            row(4, "/w", None, AgentState::Lost, 50),
        ];
        let g = group_agents(&rows, home);
        let ids: Vec<u64> = g[0].agents.iter().map(|r| r.info.id).collect();
        assert_eq!(ids, vec![3, 2, 1, 4]);
    }

    fn info_with(labels: &[(&str, &str)]) -> AgentInfo {
        AgentInfo {
            id: 7,
            program: "/usr/bin/claude".into(),
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn display_name_is_the_name_else_the_program() {
        let named = info_with(&[("name", "lto-falcon")]);
        assert_eq!(display_name(&named), "lto-falcon");
        assert_eq!(display_name(&info_with(&[])), "claude");
        assert_eq!(display_name(&info_with(&[("name", "")])), "claude");
        assert_eq!(program_and_id(&named), "claude · 7");
    }

    #[test]
    fn chips_hide_the_name_project_and_core_labels() {
        let info = info_with(&[
            ("name", "x"),
            ("project", "fleetd"),
            ("fleet.parent", "3"),
            ("role", "reviewer"),
            ("kind", "shell"),
        ]);
        assert_eq!(
            label_chips(&info),
            [
                ("kind".to_owned(), "shell".to_owned()),
                ("role".to_owned(), "reviewer".to_owned())
            ]
        );
    }

    #[test]
    fn matching_uses_names_labels_program_and_id() {
        let mut r = row(7, "/w", None, AgentState::Running, 1);
        r.info = AgentInfo {
            cwd: "/w".into(),
            ..info_with(&[("name", "LTO-falcon"), ("role", "reviewer")])
        };
        let home = Path::new("/h");
        let name = display_name(&r.info);
        for q in ["", "falcon", "lto", "reviewer", "role=rev", "claude", "7"] {
            assert!(query_matches(q, &r, &name, home), "{q}");
        }
        for q in ["otter", "role=coder", "77"] {
            assert!(!query_matches(q, &r, &name, home), "{q}");
        }
    }

    fn labelled(mut r: AgentRow, k: &str, v: &str) -> AgentRow {
        r.info.labels.insert(k.into(), v.into());
        r
    }

    fn name_of(r: &AgentRow) -> String {
        format!("agent-{}", r.info.id)
    }

    #[test]
    fn query_matches_name_cwd_and_labels_ignoring_case() {
        let home = Path::new("/Users/me");
        let mut r = row(7, "/Users/me/code/Fleetd", None, AgentState::Running, 1);
        r.info.program = "/usr/local/bin/claude".into();
        let r = labelled(r, "role", "Reviewer");
        let m = |q: &str| query_matches(q, &r, "Fix the Bell", home);
        assert!(m(""));
        assert!(m("   "));
        // The row's name, and the program it runs.
        assert!(m("bell"));
        assert!(m("CLAUDE"));
        // The cwd, as stored and as shown with `~`.
        assert!(m("code/fleetd"));
        assert!(m("~/code"));
        // Label keys, values and `key=value`.
        assert!(m("reviewer"));
        assert!(m("role=rev"));
        // Every word must match, somewhere.
        assert!(m("bell reviewer"));
        assert!(!m("bell coder"));
        assert!(!m("zzz"));
    }

    #[test]
    fn role_filter_matches_the_agents_role() {
        let home = Path::new("/Users/me");
        let r = labelled(
            row(7, "/w", None, AgentState::Running, 1),
            "fleet.role",
            "coder",
        );
        assert!(query_matches("role:coder", &r, "x", home));
        assert!(query_matches("ROLE:Coder", &r, "x", home));
        assert!(!query_matches("role:cod", &r, "x", home));
        assert!(!query_matches("role:overseer", &r, "x", home));
        // A chip's filter is exact: `coder` does not pick `coder-copy`.
        let copy = labelled(
            row(9, "/w", None, AgentState::Running, 1),
            "fleet.role",
            "coder-copy",
        );
        assert!(!query_matches("role:coder", &copy, "x", home));
        assert!(query_matches("role:coder-copy", &copy, "x", home));
        let plain = labelled(row(8, "/w", None, AgentState::Running, 1), "role", "coder");
        // A plain `role` label is a user label: `role=coder`, not `role:`.
        assert!(!query_matches("role:coder", &plain, "x", home));
        assert!(query_matches("role=coder", &plain, "x", home));
    }

    #[test]
    fn status_filters_use_the_agent_status_and_state() {
        let running = row(1, "/w", None, AgentState::Running, 1);
        let exited = row(2, "/w", None, AgentState::Exited, 1);
        let lost = row(3, "/w", None, AgentState::Lost, 1);
        use AgentStatus::*;
        let f = |s: StatusFilter, r: &AgentRow, st: Option<AgentStatus>| s.matches(r, st);
        assert!(f(StatusFilter::All, &running, Some(Working)));
        assert!(f(StatusFilter::All, &exited, None));
        assert!(f(StatusFilter::NeedsYou, &running, Some(NeedsYou)));
        assert!(!f(StatusFilter::NeedsYou, &running, Some(Working)));
        assert!(!f(StatusFilter::NeedsYou, &running, Some(Idle)));
        // A shell has no status: never needs you, but runs and exits.
        assert!(!f(StatusFilter::NeedsYou, &running, None));
        assert!(f(StatusFilter::Running, &running, Some(NeedsYou)));
        assert!(f(StatusFilter::Running, &running, Some(Idle)));
        assert!(f(StatusFilter::Running, &running, None));
        assert!(!f(StatusFilter::Running, &exited, Some(Done)));
        assert!(f(StatusFilter::Exited, &exited, Some(Done)));
        assert!(f(StatusFilter::Exited, &lost, Some(Failed)));
        assert!(f(StatusFilter::Exited, &exited, None));
        assert!(!f(StatusFilter::Exited, &running, Some(Working)));
        assert_eq!(
            StatusFilter::ALL.map(StatusFilter::label),
            ["All", "Needs you", "Running", "Exited"]
        );
    }

    #[test]
    fn filtered_groups_hide_misses_and_empty_groups() {
        let home = Path::new("/h");
        let rows = [
            labelled(
                row(1, "/a", Some("alpha"), AgentState::Running, 1),
                "role",
                "coder",
            ),
            row(2, "/a", Some("alpha"), AgentState::Exited, 2),
            row(3, "/b", Some("beta"), AgentState::Running, 3),
        ];
        let statuses = HashMap::from([
            (1, AgentStatus::NeedsYou),
            (2, AgentStatus::Done),
            (3, AgentStatus::Working),
        ]);
        let none = BTreeSet::new();
        let ids = |g: &[SidebarGroup]| -> Vec<(String, Vec<u64>)> {
            g.iter()
                .map(|g| {
                    (
                        g.title.clone(),
                        g.agents.iter().map(|r| r.info.id).collect(),
                    )
                })
                .collect()
        };
        let all = sidebar_groups(
            &rows,
            home,
            &Filter::default(),
            &name_of,
            &statuses,
            &none,
            &HashMap::new(),
        );
        assert_eq!(
            ids(&all),
            [("alpha".into(), vec![1, 2]), ("beta".into(), vec![3])]
        );
        assert!(all.iter().all(|g| !g.collapsed));

        let coder = Filter {
            query: "coder".into(),
            status: StatusFilter::All,
        };
        let g = sidebar_groups(
            &rows,
            home,
            &coder,
            &name_of,
            &statuses,
            &none,
            &HashMap::new(),
        );
        assert_eq!(ids(&g), [("alpha".into(), vec![1])]);

        let exited = Filter {
            query: String::new(),
            status: StatusFilter::Exited,
        };
        let g = sidebar_groups(
            &rows,
            home,
            &exited,
            &name_of,
            &statuses,
            &none,
            &HashMap::new(),
        );
        assert_eq!(ids(&g), [("alpha".into(), vec![2])]);

        // The name matches too.
        let named = Filter {
            query: "agent-3".into(),
            status: StatusFilter::Running,
        };
        let g = sidebar_groups(
            &rows,
            home,
            &named,
            &name_of,
            &statuses,
            &none,
            &HashMap::new(),
        );
        assert_eq!(ids(&g), [("beta".into(), vec![3])]);
        assert!(!Filter::default().is_active());
        assert!(named.is_active());
    }

    #[test]
    fn a_collapsed_group_keeps_its_header_and_count() {
        let home = Path::new("/h");
        let rows = [
            row(1, "/a", Some("alpha"), AgentState::Running, 1),
            row(2, "/a", Some("alpha"), AgentState::Exited, 2),
            row(3, "/b", Some("beta"), AgentState::Running, 3),
        ];
        let statuses = HashMap::new();
        let collapsed = BTreeSet::from(["alpha".to_owned()]);
        let g = sidebar_groups(
            &rows,
            home,
            &Filter::default(),
            &name_of,
            &statuses,
            &collapsed,
            &HashMap::new(),
        );
        assert_eq!(g[0].title, "alpha");
        assert!(g[0].collapsed);
        assert!(g[0].agents.is_empty());
        assert_eq!(g[0].count, 2);
        assert!(!g[1].collapsed);
        assert_eq!((g[1].agents.len(), g[1].count), (1, 1));

        // A status filter keeps it collapsed and counts what matches.
        let running = Filter {
            query: String::new(),
            status: StatusFilter::Running,
        };
        let g = sidebar_groups(
            &rows,
            home,
            &running,
            &name_of,
            &statuses,
            &collapsed,
            &HashMap::new(),
        );
        assert!(g[0].collapsed);
        assert_eq!(g[0].count, 1);

        // Typed text opens it, to show what matched; the remembered
        // collapse is untouched.
        let typed = Filter {
            query: "/a".into(),
            status: StatusFilter::All,
        };
        let g = sidebar_groups(
            &rows,
            home,
            &typed,
            &name_of,
            &statuses,
            &collapsed,
            &HashMap::new(),
        );
        assert_eq!(g.len(), 1);
        assert!(!g[0].collapsed);
        assert_eq!(g[0].agents.len(), 2);
    }

    fn in_repo(mut r: AgentRow, repo: &str, worktree: &str, branch: &str) -> AgentRow {
        r.info.git = Some(fleet_proto::GitInfo {
            repo: repo.into(),
            worktree: worktree.into(),
            branch: branch.into(),
            detached: false,
            main_checkout: String::new(),
        });
        r
    }

    #[test]
    fn grouping_by_repo_joins_worktrees_and_falls_back_to_folder() {
        let home = Path::new("/h");
        let rows = [
            in_repo(
                row(1, "/h/fleetd", None, AgentState::Running, 1),
                "fleetd",
                "",
                "main",
            ),
            in_repo(
                row(
                    2,
                    "/h/fleetd-wt/issue-97",
                    Some("gui"),
                    AgentState::Running,
                    2,
                ),
                "fleetd",
                "issue-97",
                "feat/git",
            ),
            row(3, "/h/notes", None, AgentState::Running, 3),
        ];
        let titles = |g: Vec<Group>| -> Vec<(String, Vec<u64>)> {
            g.into_iter()
                .map(|g| (g.title, g.agents.iter().map(|r| r.info.id).collect()))
                .collect()
        };
        assert_eq!(
            titles(group_agents_by(&rows, home, GroupBy::Repo)),
            [
                ("fleetd".to_owned(), vec![2, 1]),
                ("~/notes".to_owned(), vec![3])
            ]
        );
        assert_eq!(
            titles(group_agents_by(&rows, home, GroupBy::Folder)),
            [
                ("gui".to_owned(), vec![2]),
                ("~/fleetd".to_owned(), vec![1]),
                ("~/notes".to_owned(), vec![3])
            ]
        );
        assert_eq!(
            group_agents(&rows, home),
            group_agents_by(&rows, home, GroupBy::Folder)
        );
    }

    #[test]
    fn the_filter_matches_the_branch_and_worktree() {
        let home = Path::new("/h");
        let r = in_repo(
            row(1, "/h/w", None, AgentState::Running, 1),
            "fleetd",
            "issue-97",
            "fix/freeze-timeout",
        );
        for q in ["freeze", "FIX/", "issue-97", "fleetd"] {
            assert!(query_matches(q, &r, "x", home), "{q}");
        }
        assert!(!query_matches("feat/", &r, "x", home));
    }

    #[test]
    fn toggling_a_group_adds_then_removes_it() {
        let mut set = BTreeSet::new();
        toggle_collapsed(&mut set, "alpha");
        assert!(set.contains("alpha"));
        toggle_collapsed(&mut set, "alpha");
        assert!(set.is_empty());
    }
}
