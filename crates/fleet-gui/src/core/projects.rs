//! Projects in the GUI (projects spec §4, ADR 0143): the project shown
//! (or All), each project's own tabs, which agents a project holds, its
//! badge, and the forms over the `projects` workflow's actions.
//!
//! Membership is `fleet_client::projects`' (ADR 0140), cached here and
//! computed again only when the agent list or the project list changes,
//! never per frame.

use std::collections::{BTreeMap, HashMap, HashSet};

use fleet_client::projects::{
    LS_ACTION, Listing, PROJECT_LABEL, Project, parse_listing, project_of_agent, stamp_for,
};
use fleet_client::tree::{PARENT_LABEL, parent_of};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{ActionResult, ParamValue, RunAction, StringList};

use super::session::{AgentRow, PaneId};
use super::sidebar::ended;
use super::status::AgentStatus;
use super::tabs::Tabs;

/// A view: a project's name, or `None` for All.
pub type View = Option<String>;

/// The `projects` workflow's actions.
pub const NEW_ACTION: &str = "projects.new";
pub const EDIT_ACTION: &str = "projects.edit";
pub const DELETE_ACTION: &str = "projects.delete";

/// The tabs of the views not shown, opened this session: their panes
/// stay attached (as hidden tabs, ADR 0061), so switching back is
/// instant and never detaches or kills anything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parked {
    tabs: BTreeMap<View, Tabs>,
}

impl Parked {
    pub fn get(&self, view: &View) -> Option<&Tabs> {
        self.tabs.get(view)
    }

    /// Every parked view and its tabs.
    pub fn iter(&self) -> impl Iterator<Item = (&View, &Tabs)> {
        self.tabs.iter()
    }

    pub fn clear(&mut self) {
        self.tabs.clear();
    }

    /// Every parked pane.
    pub fn panes(&self) -> Vec<PaneId> {
        self.tabs.values().flat_map(Tabs::panes).collect()
    }

    pub fn has_pane(&self, pane: PaneId) -> bool {
        self.tabs.values().any(|t| t.tab_of(pane).is_some())
    }

    /// The agent a parked pane shows.
    pub fn agent(&self, pane: PaneId) -> Option<u64> {
        self.tabs.values().find_map(|t| t.agent(pane))
    }

    /// Sets a parked pane's agent; `true` if it is parked.
    pub fn set_agent(&mut self, pane: PaneId, agent: Option<u64>) -> bool {
        match self.tabs.values_mut().find(|t| t.tab_of(pane).is_some()) {
            Some(t) => {
                t.set_agent(pane, agent);
                true
            }
            None => false,
        }
    }

    /// Every parked pane showing `old` shows `new`; `true` if one did.
    pub fn replace_agent(&mut self, old: u64, new: Option<u64>) -> bool {
        let mut any = false;
        for t in self.tabs.values_mut() {
            any |= !t.replace_agent(old, new).is_empty();
        }
        any
    }

    /// The lowest pane id no parked tab has handed out.
    pub fn next_free(&self) -> u32 {
        self.tabs.values().map(Tabs::next_free).max().unwrap_or(1)
    }

    /// A project was renamed: its parked tabs follow.
    pub fn rename(&mut self, old: &str, new: &str) {
        if let Some(t) = self.tabs.remove(&Some(old.to_owned())) {
            self.tabs.insert(Some(new.to_owned()), t);
        }
    }
}

/// Shows view `to`: the shown tabs are parked under `current`, and `to`'s
/// come back, parked (still attached), else `saved` (its saved tabs, a
/// tab reusing a pane id in use dropped), else one empty pane. New panes
/// take ids from `floor` (the saved state's) up, so ids stay unique across
/// every view. Returns the panes that need opening (`None`: `to` is
/// already shown).
pub fn switch(
    shown: &mut Tabs,
    current: &mut View,
    parked: &mut Parked,
    to: View,
    saved: Option<Tabs>,
    floor: u32,
) -> Option<Vec<PaneId>> {
    if *current == to {
        return None;
    }
    let old = std::mem::replace(current, to.clone());
    let leaving = std::mem::take(shown);
    parked.tabs.insert(old, leaving);
    let (mut next, opened) = match parked.tabs.remove(&to) {
        Some(t) => (t, Vec::new()),
        None => {
            let live: HashSet<PaneId> = parked.panes().into_iter().collect();
            let restored = saved
                .and_then(|t| Tabs::from_saved_avoiding(&t.to_saved(), &|p| live.contains(&p)));
            let floor = floor.max(parked.next_free());
            let t = restored.unwrap_or_else(|| Tabs::single_at(PaneId(floor)));
            let panes = t.panes();
            (t, panes)
        }
    };
    next.reserve_ids(floor.max(parked.next_free()));
    *shown = next;
    Some(opened)
}

/// Which project each agent's tree belongs to, as of the last change.
///
/// A project view shows whole trees (projects spec §2): a tree goes where
/// its **root** belongs (`project_of` of the root), so a child working in
/// `/tmp` stays with its parent, and a child inside a project's folder
/// whose root is elsewhere is not shown there as an orphan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Membership {
    of: HashMap<u64, String>,
    /// How many times it was computed (tests: never per frame).
    computed: u64,
}

impl Membership {
    /// Computes membership again (the agent list or the project list
    /// changed; see [`inputs_changed`]).
    pub fn update(&mut self, agents: &[AgentRow], projects: &[Project]) {
        self.of.clear();
        let parent: HashMap<u64, u64> = agents
            .iter()
            .filter_map(|r| parent_of(&r.info).map(|p| (r.info.id, p)))
            .collect();
        let by_id: HashMap<u64, &AgentRow> = agents.iter().map(|r| (r.info.id, r)).collect();
        let mut root_project: HashMap<u64, Option<&str>> = HashMap::new();
        for r in agents {
            // Up to the oldest ancestor the list holds (a cycle stops).
            let mut root = r.info.id;
            for _ in 0..agents.len() {
                match parent.get(&root) {
                    Some(p) if by_id.contains_key(p) => root = *p,
                    _ => break,
                }
            }
            let p = *root_project
                .entry(root)
                .or_insert_with(|| project_of_agent(&by_id[&root].info, projects));
            if let Some(p) = p {
                self.of.insert(r.info.id, p.to_owned());
            }
        }
        self.computed += 1;
    }

    pub fn project_of(&self, agent: u64) -> Option<&str> {
        self.of.get(&agent).map(String::as_str)
    }

    /// `agent` is shown in `view` (All shows everything).
    pub fn in_view(&self, agent: u64, view: &View) -> bool {
        match view {
            None => true,
            Some(p) => self.project_of(agent) == Some(p.as_str()),
        }
    }

    pub fn computed(&self) -> u64 {
        self.computed
    }
}

/// What membership is computed from changed between two agent lists:
/// an agent came or went, or its parent, `project` label, cwd or main
/// checkout changed. Output, status and exits leave it as it is.
pub fn inputs_changed(old: &[AgentRow], new: &[AgentRow]) -> bool {
    fn same(a: &AgentRow, b: &AgentRow) -> bool {
        let main = |r: &AgentRow| r.info.git.as_ref().map(|g| g.main_checkout.clone());
        a.info.id == b.info.id
            && a.info.cwd == b.info.cwd
            && a.info.labels.get(PROJECT_LABEL) == b.info.labels.get(PROJECT_LABEL)
            && a.info.labels.get(PARENT_LABEL) == b.info.labels.get(PARENT_LABEL)
            && main(a) == main(b)
    }
    old.len() != new.len() || old.iter().zip(new).any(|(a, b)| !same(a, b))
}

/// The rows view `view` shows (All: none are dropped).
pub fn rows_in(agents: &[AgentRow], m: &Membership, view: &View) -> Vec<AgentRow> {
    agents
        .iter()
        .filter(|r| m.in_view(r.info.id, view))
        .cloned()
        .collect()
}

/// A project's badge: its agents needing you (ADR 0042) and, second,
/// those that ended since the project was last shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Badge {
    pub needs_you: usize,
    pub ended: usize,
}

impl Badge {
    /// "1 needs you", "2 need you · 1 ended"; `None` when there is
    /// nothing to say.
    pub fn text(self) -> Option<String> {
        let need = match self.needs_you {
            0 => None,
            1 => Some("1 needs you".to_owned()),
            n => Some(format!("{n} need you")),
        };
        let ended = (self.ended > 0).then(|| format!("{} ended", self.ended));
        match (need, ended) {
            (Some(n), Some(e)) => Some(format!("{n} · {e}")),
            (n, e) => n.or(e),
        }
    }
}

/// Each project's badge. `seen` holds, per project, the ended agents it
/// had when last shown.
pub fn badges(
    agents: &[AgentRow],
    m: &Membership,
    statuses: &HashMap<u64, AgentStatus>,
    seen: &HashMap<String, HashSet<u64>>,
) -> BTreeMap<String, Badge> {
    let mut out: BTreeMap<String, Badge> = BTreeMap::new();
    for r in agents {
        let id = r.info.id;
        let Some(p) = m.project_of(id) else { continue };
        let b = out.entry(p.to_owned()).or_default();
        if statuses.get(&id) == Some(&AgentStatus::NeedsYou) {
            b.needs_you += 1;
        }
        if ended(r) && !seen.get(p).is_some_and(|s| s.contains(&id)) {
            b.ended += 1;
        }
    }
    out
}

/// The ended agents of project `project` now: what it has seen once shown.
pub fn ended_in(agents: &[AgentRow], m: &Membership, project: &str) -> HashSet<u64> {
    agents
        .iter()
        .filter(|r| ended(r) && m.project_of(r.info.id) == Some(project))
        .map(|r| r.info.id)
        .collect()
}

/// The picker's badge in the bar: what other projects than `current` hold
/// for you ("rent-web • 1 needs you"; several: the total). Only agents
/// needing you count here; the menu shows the rest.
pub fn bar_badge(badges: &BTreeMap<String, Badge>, current: &View) -> Option<String> {
    let others: Vec<(&String, &Badge)> = badges
        .iter()
        .filter(|(p, b)| Some(*p) != current.as_ref() && b.needs_you > 0)
        .collect();
    match others.as_slice() {
        [] => None,
        [(p, b)] => Some(format!("{p} • {}", Badge { ended: 0, ..**b }.text()?)),
        many => {
            let n: usize = many.iter().map(|(_, b)| b.needs_you).sum();
            Some(format!("{n} need you"))
        }
    }
}

/// The picker's title for `view`.
pub fn view_title(view: &View) -> &str {
    view.as_deref().unwrap_or("All")
}

/// The picker's menu: All, then each project with its badge; the current
/// one checked.
pub fn menu_items(
    projects: &[Project],
    badges: &BTreeMap<String, Badge>,
    current: &View,
) -> Vec<(View, String, bool)> {
    let mut out = vec![(None, "All".to_owned(), current.is_none())];
    for p in projects {
        let title = match badges.get(&p.name).and_then(|b| b.text()) {
            Some(b) => format!("{} — {b}", p.name),
            None => p.name.clone(),
        };
        let checked = current.as_deref() == Some(p.name.as_str());
        out.push((Some(p.name.clone()), title, checked));
    }
    out
}

/// Where a click on agent `agent_project`'s notification or toast goes
/// while `current` is shown: `None` to stay (All shows everything, and an
/// agent of the shown project is there), else the view to switch to (the
/// agent's project, or All for an agent in none).
pub fn reveal_view(current: &View, agent_project: Option<&str>) -> Option<View> {
    let current = current.as_deref()?;
    if agent_project == Some(current) {
        return None;
    }
    Some(agent_project.map(str::to_owned))
}

/// The project named `view`, if it is one of `projects`.
pub fn find<'a>(projects: &'a [Project], view: &View) -> Option<&'a Project> {
    let name = view.as_deref()?;
    projects.iter().find(|p| p.name == name)
}

/// The folders the New agent sheet offers in `project`: its default
/// folder, its other folders, then the rest of `dirs` (deduplicated).
pub fn dirs_for(project: Option<&Project>, dirs: Vec<String>) -> Vec<String> {
    let Some(p) = project else { return dirs };
    let mut out: Vec<String> = Vec::new();
    let first = p.start_folder().map(str::to_owned);
    for d in first
        .into_iter()
        .chain(p.folders.iter().cloned())
        .chain(dirs)
    {
        if !d.is_empty() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// The project to stamp on the user's spawn `row` (see
/// [`fleet_client::projects::stamp_for`]), with `real_cwd` its cwd as a
/// real path where the GUI can resolve one.
pub fn stamp<'a>(row: &AgentRow, real_cwd: &str, projects: &'a [Project]) -> Option<&'a str> {
    stamp_for(&row.info, real_cwd, projects)
}

/// `projects.ls`.
pub fn ls_call() -> RunAction {
    RunAction {
        name: LS_ACTION.to_owned(),
        params: HashMap::new(),
        cwd: String::new(),
    }
}

/// `projects.ls`'s answer: the projects, and whether the daemon stamps
/// `project` at spawn itself (ADR 0144).
pub fn ls_outcome(result: Result<ActionResult, String>) -> Result<Listing, String> {
    match result?.outcome {
        Some(Outcome::Data(d)) => parse_listing(&d.json),
        Some(Outcome::Refused(r)) => Err(r.reason),
        _ => Err(format!("{LS_ACTION} answered no data")),
    }
}

/// An edit's answer: its message, or why it failed.
pub fn edit_outcome(result: Result<ActionResult, String>) -> Result<String, String> {
    match result?.outcome {
        Some(Outcome::Done(d)) => Ok(d.message),
        Some(Outcome::Refused(r)) => Err(r.reason),
        Some(_) => Ok(String::new()),
        None => Err("the action answered nothing".to_owned()),
    }
}

/// Settings › Projects' form: a new project (`editing` unset) or an edit
/// of `editing`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectForm {
    pub editing: Option<String>,
    pub name: String,
    /// Comma-separated folders.
    pub folders: String,
    /// Empty: the first folder.
    pub default_folder: String,
}

impl ProjectForm {
    /// The form editing `p`.
    pub fn edit(p: &Project) -> ProjectForm {
        ProjectForm {
            editing: Some(p.name.clone()),
            name: p.name.clone(),
            folders: p.folders.join(", "),
            default_folder: p.default_folder.clone().unwrap_or_default(),
        }
    }

    /// The form's folders, trimmed, empty ones dropped.
    pub fn folder_list(&self) -> Vec<String> {
        self.folders
            .split(',')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// The action the form runs. Folders go as typed (`~` is the daemon's
    /// home, expanded there); a relative one is refused here, as the GUI
    /// does not know which folder it would be relative to.
    pub fn call(&self) -> Result<RunAction, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Enter a name".to_owned());
        }
        let folders = self.folder_list();
        if folders.is_empty() {
            return Err("Enter at least one folder".to_owned());
        }
        if let Some(f) = folders
            .iter()
            .find(|f| !f.starts_with('/') && !f.starts_with('~'))
        {
            return Err(format!("{f}: give an absolute or ~/ folder"));
        }
        let default = self.default_folder.trim();
        let mut params = HashMap::from([("folders".to_owned(), list(folders))]);
        let action = match &self.editing {
            None => {
                params.insert("name".into(), string(name));
                if !default.is_empty() {
                    params.insert("default_folder".into(), string(default));
                }
                NEW_ACTION
            }
            Some(old) => {
                params.insert("name".into(), string(old));
                params.insert("default_folder".into(), string(default));
                if name != old {
                    params.insert("rename_to".into(), string(name));
                }
                EDIT_ACTION
            }
        };
        Ok(RunAction {
            name: action.to_owned(),
            params,
            cwd: String::new(),
        })
    }

    /// The rename the form asks for: old and new names.
    pub fn rename(&self) -> Option<(String, String)> {
        let old = self.editing.as_ref()?;
        let new = self.name.trim();
        (new != old && !new.is_empty()).then(|| (old.clone(), new.to_owned()))
    }
}

/// `projects.delete` of `name`.
pub fn delete_call(name: &str) -> RunAction {
    RunAction {
        name: DELETE_ACTION.to_owned(),
        params: HashMap::from([("name".to_owned(), string(name))]),
        cwd: String::new(),
    }
}

fn string(v: &str) -> ParamValue {
    ParamValue {
        value: Some(Value::String(v.to_owned())),
    }
}

fn list(items: Vec<String>) -> ParamValue {
    ParamValue {
        value: Some(Value::List(StringList { items })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::layout::Axis;
    use fleet_proto::{ActionData, ActionDone, ActionRefused, AgentInfo, AgentState};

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
            project("fleetd", &["/dev/fleetd"]),
            project("rent-web", &["/dev/rent-web", "/dev/rent-api"]),
        ]
    }

    fn row(id: u64, cwd: &str, labels: &[(&str, &str)]) -> AgentRow {
        let mut info = AgentInfo {
            id,
            cwd: cwd.into(),
            ..Default::default()
        };
        info.set_state(AgentState::Running);
        for (k, v) in labels {
            info.labels.insert((*k).into(), (*v).into());
        }
        AgentRow {
            info,
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    fn exited(id: u64, cwd: &str) -> AgentRow {
        let mut r = row(id, cwd, &[]);
        r.info.set_state(AgentState::Exited);
        r.info.exit_code = Some(0);
        r
    }

    fn all() -> View {
        None
    }

    fn named(p: &str) -> View {
        Some(p.to_owned())
    }

    #[test]
    fn switch_saves_and_restores_each_projects_tabs() {
        let mut shown = Tabs::single();
        shown.set_agent(PaneId(1), Some(7));
        let mut current = all();
        let mut parked = Parked::default();
        // A project never opened: one empty pane, above the floor.
        let opened = switch(
            &mut shown,
            &mut current,
            &mut parked,
            named("rent"),
            None,
            2,
        );
        assert_eq!(opened, Some(vec![PaneId(2)]));
        assert_eq!(shown.panes(), [PaneId(2)]);
        assert_eq!(shown.agent(PaneId(2)), None);
        shown.split(Axis::Horizontal);
        shown.set_agent(PaneId(3), Some(9));
        // Back to All: exactly as left, nothing to open.
        let opened = switch(&mut shown, &mut current, &mut parked, all(), None, 2);
        assert_eq!(opened, Some(vec![]));
        assert_eq!(shown.panes(), [PaneId(1)]);
        assert_eq!(shown.agent(PaneId(1)), Some(7));
        // And to rent again: its split and agent.
        switch(
            &mut shown,
            &mut current,
            &mut parked,
            named("rent"),
            None,
            2,
        );
        assert_eq!(shown.panes(), [PaneId(2), PaneId(3)]);
        assert_eq!(shown.agent(PaneId(3)), Some(9));
        assert_eq!(current, named("rent"));
        // The same view again: nothing happens.
        assert_eq!(
            switch(
                &mut shown,
                &mut current,
                &mut parked,
                named("rent"),
                None,
                2
            ),
            None
        );
    }

    #[test]
    fn switch_detaches_nothing() {
        // Every pane of every view opened stays somewhere: shown or parked.
        let mut shown = Tabs::single();
        shown.new_tab();
        let mut current = all();
        let mut parked = Parked::default();
        let before = shown.panes();
        switch(&mut shown, &mut current, &mut parked, named("a"), None, 3);
        switch(&mut shown, &mut current, &mut parked, named("b"), None, 3);
        let mut live = shown.panes();
        live.extend(parked.panes());
        for p in &before {
            assert!(live.contains(p), "{p:?} was dropped");
        }
        assert!(parked.has_pane(PaneId(1)));
        assert_eq!(parked.agent(PaneId(1)), None);
    }

    #[test]
    fn pane_ids_unique_across_projects() {
        let mut shown = Tabs::single();
        let mut current = all();
        let mut parked = Parked::default();
        let mut seen: HashSet<PaneId> = shown.panes().into_iter().collect();
        for name in ["a", "b", "a", "c", "b"] {
            switch(&mut shown, &mut current, &mut parked, named(name), None, 2);
            for _ in 0..2 {
                if let Some(p) = shown.split(Axis::Vertical) {
                    assert!(seen.insert(p), "{p:?} reused");
                }
            }
            if let Some(p) = shown.new_tab() {
                assert!(seen.insert(p), "{p:?} reused");
            }
            for p in shown.panes() {
                seen.insert(p);
            }
        }
        let mut every = shown.panes();
        every.extend(parked.panes());
        let unique: HashSet<_> = every.iter().collect();
        assert_eq!(unique.len(), every.len());
    }

    #[test]
    fn saved_tabs_clashing_with_live_panes_lose_that_tab() {
        let mut shown = Tabs::single();
        let mut current = all();
        let mut parked = Parked::default();
        // rent's saved tabs reuse pane 1, live in All.
        let mut saved = Tabs::single();
        saved.new_tab();
        let opened = switch(
            &mut shown,
            &mut current,
            &mut parked,
            named("rent"),
            Some(saved),
            3,
        );
        assert_eq!(opened, Some(vec![PaneId(2)]));
        assert_eq!(shown.next_free(), 3);
    }

    #[test]
    fn never_opened_project_starts_with_one_empty_pane() {
        let mut shown = Tabs::single();
        let mut current = all();
        let mut parked = Parked::default();
        switch(&mut shown, &mut current, &mut parked, named("x"), None, 40);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown.panes(), [PaneId(40)]);
        assert_eq!(shown.agent(PaneId(40)), None);
    }

    #[test]
    fn parked_panes_follow_restarts_and_removals() {
        let mut shown = Tabs::single();
        shown.set_agent(PaneId(1), Some(4));
        let mut current = all();
        let mut parked = Parked::default();
        switch(&mut shown, &mut current, &mut parked, named("x"), None, 2);
        assert!(parked.replace_agent(4, Some(5)));
        assert_eq!(parked.agent(PaneId(1)), Some(5));
        assert!(parked.set_agent(PaneId(1), None));
        assert!(!parked.set_agent(PaneId(2), None));
        parked.rename("x", "y");
        assert!(parked.get(&named("y")).is_none());
        let mut p = Parked::default();
        p.tabs.insert(named("x"), Tabs::single());
        p.rename("x", "y");
        assert!(p.get(&named("y")).is_some());
    }

    #[test]
    fn membership_and_views() {
        let ps = projects();
        let agents = vec![
            row(1, "/dev/fleetd/src", &[]),
            row(2, "/dev/rent-api", &[]),
            row(3, "/elsewhere", &[("project", "fleetd")]),
            row(4, "/tmp", &[]),
            // A label naming a deleted project: in no project.
            row(5, "/dev/fleetd", &[("project", "gone")]),
        ];
        let mut m = Membership::default();
        m.update(&agents, &ps);
        assert_eq!(m.computed(), 1);
        assert_eq!(m.project_of(1), Some("fleetd"));
        assert_eq!(m.project_of(2), Some("rent-web"));
        assert_eq!(m.project_of(3), Some("fleetd"));
        assert_eq!(m.project_of(4), None);
        assert_eq!(m.project_of(5), None);
        let ids = |m: &Membership, v: &View| -> Vec<u64> {
            rows_in(&agents, m, v).iter().map(|r| r.info.id).collect()
        };
        assert_eq!(ids(&m, &named("fleetd")), [1, 3]);
        assert_eq!(ids(&m, &named("rent-web")), [2]);
        assert_eq!(ids(&m, &all()), [1, 2, 3, 4, 5]);
        // The project deleted: everyone shows in All only.
        m.update(&agents, &[]);
        assert_eq!(ids(&m, &named("fleetd")), Vec::<u64>::new());
        assert_eq!(ids(&m, &all()), [1, 2, 3, 4, 5]);
    }

    fn child(id: u64, cwd: &str, parent: u64) -> AgentRow {
        row(id, cwd, &[("fleet.parent", &parent.to_string())])
    }

    #[test]
    fn a_tree_goes_where_its_root_belongs() {
        let ps = projects();
        let agents = vec![
            // An unlabelled fleetd tree: a child in /tmp stays with it.
            row(1, "/dev/fleetd", &[]),
            child(2, "/tmp/scratch", 1),
            child(3, "/tmp/deeper", 2),
            // A root outside every project, with a child inside rent's
            // folder: not in rent as an orphan root.
            row(4, "/tmp", &[]),
            child(5, "/dev/rent-web/x", 4),
            // A child whose parent is gone from the list is its own root.
            child(6, "/dev/rent-web", 99),
        ];
        let mut m = Membership::default();
        m.update(&agents, &ps);
        assert_eq!(m.project_of(2), Some("fleetd"));
        assert_eq!(m.project_of(3), Some("fleetd"));
        assert_eq!(m.project_of(5), None);
        assert_eq!(m.project_of(6), Some("rent-web"));
        let ids: Vec<u64> = rows_in(&agents, &m, &named("fleetd"))
            .iter()
            .map(|r| r.info.id)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
        let ids: Vec<u64> = rows_in(&agents, &m, &named("rent-web"))
            .iter()
            .map(|r| r.info.id)
            .collect();
        assert_eq!(ids, [6]);
        // A parent loop never hangs.
        let looped = vec![child(7, "/dev/fleetd", 8), child(8, "/tmp", 7)];
        m.update(&looped, &ps);
    }

    #[test]
    fn only_membership_inputs_count_as_changes() {
        let a = vec![row(1, "/dev/fleetd", &[])];
        let mut b = a.clone();
        b[0].last_line = "output".into();
        b[0].info.set_state(AgentState::Exited);
        assert!(!inputs_changed(&a, &b));
        let mut c = a.clone();
        c[0].info.cwd = "/tmp".into();
        assert!(inputs_changed(&a, &c));
        let mut d = a.clone();
        d[0].info.labels.insert("project".into(), "x".into());
        assert!(inputs_changed(&a, &d));
        let mut e = a.clone();
        e[0].info.git = Some(fleet_proto::GitInfo {
            main_checkout: "/dev/fleetd".into(),
            ..Default::default()
        });
        assert!(inputs_changed(&a, &e));
        assert!(inputs_changed(&a, &[]));
        assert!(inputs_changed(&a, &[child(1, "/dev/fleetd", 2)]));
    }

    #[test]
    fn badge_counts_waiting_in_other_projects() {
        let ps = projects();
        let agents = vec![
            row(1, "/dev/fleetd", &[]),
            row(2, "/dev/rent-web", &[]),
            row(3, "/dev/rent-web/x", &[]),
            exited(4, "/dev/rent-web"),
            exited(5, "/dev/rent-web"),
            row(6, "/tmp", &[]),
        ];
        let mut m = Membership::default();
        m.update(&agents, &ps);
        let statuses = HashMap::from([
            (1, AgentStatus::NeedsYou),
            (2, AgentStatus::NeedsYou),
            (3, AgentStatus::Working),
            (6, AgentStatus::NeedsYou),
        ]);
        let seen = HashMap::from([("rent-web".to_owned(), HashSet::from([4]))]);
        let b = badges(&agents, &m, &statuses, &seen);
        assert_eq!(
            b["rent-web"],
            Badge {
                needs_you: 1,
                ended: 1
            }
        );
        assert_eq!(b["fleetd"].needs_you, 1);
        assert_eq!(
            b["rent-web"].text().as_deref(),
            Some("1 needs you · 1 ended")
        );
        assert_eq!(
            bar_badge(&b, &named("fleetd")).as_deref(),
            Some("rent-web • 1 needs you")
        );
        assert_eq!(bar_badge(&b, &all()).as_deref(), Some("2 need you"));
        assert_eq!(ended_in(&agents, &m, "rent-web"), HashSet::from([4, 5]));
        let menu = menu_items(&ps, &b, &named("rent-web"));
        assert_eq!(menu[0], (None, "All".to_owned(), false));
        assert_eq!(
            menu[1],
            (named("fleetd"), "fleetd — 1 needs you".into(), false)
        );
        assert_eq!(
            menu[2],
            (
                named("rent-web"),
                "rent-web — 1 needs you · 1 ended".into(),
                true
            )
        );
        assert_eq!(Badge::default().text(), None);
        assert_eq!(
            Badge {
                needs_you: 2,
                ended: 0
            }
            .text()
            .as_deref(),
            Some("2 need you")
        );
    }

    #[test]
    fn a_click_switches_only_when_the_agent_is_elsewhere() {
        assert_eq!(reveal_view(&all(), Some("rent")), None);
        assert_eq!(reveal_view(&named("rent"), Some("rent")), None);
        assert_eq!(
            reveal_view(&named("fleetd"), Some("rent")),
            Some(named("rent"))
        );
        assert_eq!(reveal_view(&named("fleetd"), None), Some(all()));
    }

    #[test]
    fn a_projects_folders_come_first() {
        let mut p = project("r", &["/a", "/b"]);
        p.default_folder = Some("/b".into());
        assert_eq!(
            dirs_for(Some(&p), vec!["/c".into(), "/a".into()]),
            ["/b", "/a", "/c"]
        );
        assert_eq!(dirs_for(None, vec!["/c".into()]), ["/c"]);
        assert_eq!(find(&projects(), &named("fleetd")).unwrap().name, "fleetd");
        assert!(find(&projects(), &all()).is_none());
        assert!(find(&projects(), &named("nope")).is_none());
    }

    #[test]
    fn stamps_a_user_spawn_from_its_real_folder() {
        let ps = projects();
        let r = row(1, "/link/fleetd", &[]);
        assert_eq!(stamp(&r, "/dev/fleetd", &ps), Some("fleetd"));
        let child = row(2, "/dev/fleetd", &[("fleet.parent", "1")]);
        assert_eq!(stamp(&child, "/dev/fleetd", &ps), None);
        let role = row(3, "/dev/fleetd", &[("project", "rent-web")]);
        assert_eq!(stamp(&role, "/dev/fleetd", &ps), None);
    }

    fn str_param(c: &RunAction, k: &str) -> Option<String> {
        match c.params.get(k)?.value.as_ref()? {
            Value::String(s) => Some(s.clone()),
            _ => None,
        }
    }

    #[test]
    fn the_form_builds_new_and_edit_calls() {
        let mut f = ProjectForm {
            name: " rent ".into(),
            folders: "~/dev/rent, /srv/api ,".into(),
            ..Default::default()
        };
        let c = f.call().unwrap();
        assert_eq!(c.name, NEW_ACTION);
        assert_eq!(str_param(&c, "name").as_deref(), Some("rent"));
        assert_eq!(
            c.params["folders"].value,
            Some(Value::List(StringList {
                items: vec!["~/dev/rent".into(), "/srv/api".into()]
            }))
        );
        assert!(!c.params.contains_key("default_folder"));
        f.default_folder = "/srv/api".into();
        assert_eq!(
            str_param(&f.call().unwrap(), "default_folder").as_deref(),
            Some("/srv/api")
        );

        let mut e = ProjectForm::edit(&Project {
            default_folder: Some("/b".into()),
            ..project("old", &["/a", "/b"])
        });
        assert_eq!(e.folders, "/a, /b");
        assert_eq!(e.rename(), None);
        e.name = "new".into();
        e.default_folder.clear();
        let c = e.call().unwrap();
        assert_eq!(c.name, EDIT_ACTION);
        assert_eq!(str_param(&c, "name").as_deref(), Some("old"));
        assert_eq!(str_param(&c, "rename_to").as_deref(), Some("new"));
        assert_eq!(str_param(&c, "default_folder").as_deref(), Some(""));
        assert_eq!(e.rename(), Some(("old".into(), "new".into())));
        let d = delete_call("old");
        assert_eq!(d.name, DELETE_ACTION);
        assert_eq!(str_param(&d, "name").as_deref(), Some("old"));
    }

    #[test]
    fn the_form_says_what_is_missing() {
        let f = ProjectForm::default();
        assert_eq!(f.call().unwrap_err(), "Enter a name");
        let f = ProjectForm {
            name: "x".into(),
            ..Default::default()
        };
        assert_eq!(f.call().unwrap_err(), "Enter at least one folder");
        let f = ProjectForm {
            name: "x".into(),
            folders: "dev/x".into(),
            ..Default::default()
        };
        assert_eq!(
            f.call().unwrap_err(),
            "dev/x: give an absolute or ~/ folder"
        );
    }

    #[test]
    fn outcomes_read_as_results() {
        let data = |json: &str| ActionResult {
            outcome: Some(Outcome::Data(ActionData { json: json.into() })),
        };
        let old = ls_outcome(Ok(data(r#"{"projects":[{"name":"a","folders":["/a"]}]}"#))).unwrap();
        assert_eq!(old.projects[0].name, "a");
        assert!(!old.stamps_at_spawn);
        let new = ls_outcome(Ok(data(r#"{"projects":[],"stamps_at_spawn":true}"#))).unwrap();
        assert!(new.stamps_at_spawn);
        assert!(ls_outcome(Ok(data("nope"))).is_err());
        assert_eq!(ls_outcome(Err("down".into())).unwrap_err(), "down");
        let done = ActionResult {
            outcome: Some(Outcome::Done(ActionDone {
                message: "made".into(),
            })),
        };
        assert!(ls_outcome(Ok(done.clone())).is_err());
        assert_eq!(edit_outcome(Ok(done)).unwrap(), "made");
        let refused = ActionResult {
            outcome: Some(Outcome::Refused(ActionRefused {
                reason: "overlaps fleetd".into(),
                ..Default::default()
            })),
        };
        assert_eq!(edit_outcome(Ok(refused)).unwrap_err(), "overlaps fleetd");
        assert_eq!(ls_call().name, LS_ACTION);
    }
}
