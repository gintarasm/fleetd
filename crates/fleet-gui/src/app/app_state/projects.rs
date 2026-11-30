//! Projects (projects spec §4, ADR 0143).

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use fleet_client::projects::Project;
use gpui::{App, Context};

use crate::core::projects::{self, Badge, Membership, View};
use crate::core::session::{AgentRow, PaneId};
use crate::core::tabs::Tabs;
use crate::core::target::Target;

use super::{AppState, STAMP_WAIT, real_dir};

/// Projects (projects spec §4, ADR 0143).
impl AppState {
    /// The project shown; `None`: All.
    pub fn project(&self) -> &View {
        &self.project
    }

    /// The daemon's projects as last listed.
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// The daemon has the projects workflow.
    pub fn has_projects(&self) -> bool {
        self.actions.has(fleet_client::projects::LS_ACTION)
    }

    /// The picker and its palette rows are offered: the daemon has
    /// projects, or a project view is shown (All is always a way out).
    pub fn offers_projects(&self) -> bool {
        self.has_projects() || self.project.is_some()
    }

    /// `projects.ls` answered this session.
    pub fn projects_listed(&self) -> bool {
        self.projects_listed
    }

    /// The shown project, while it is one the daemon lists.
    pub fn current_project(&self) -> Option<&Project> {
        projects::find(&self.projects, &self.project)
    }

    pub fn membership(&self) -> &Membership {
        &self.membership
    }

    /// Each project's badge.
    pub fn badges(&self) -> &BTreeMap<String, Badge> {
        &self.badges
    }

    /// The agents the sidebar and the graph show: the shown project's
    /// (All, or before the projects are listed: every agent). No copy.
    pub fn shown_agents(&self) -> &[AgentRow] {
        if self.project.is_none() || !self.projects_listed {
            &self.agents
        } else {
            &self.project_rows
        }
    }

    /// The tabs of a view not shown, opened this session (tests).
    pub fn parked_tabs(&self, view: &View) -> Option<&Tabs> {
        self.parked.get(view)
    }

    /// The agent `pane` shows, in any tab of any view.
    pub(super) fn pane_agent(&self, pane: PaneId) -> Option<u64> {
        self.tabs.agent(pane).or_else(|| self.parked.agent(pane))
    }

    pub(super) fn set_pane_agent(&mut self, pane: PaneId, agent: Option<u64>) {
        if self.tabs.tab_of(pane).is_some() {
            self.tabs.set_agent(pane, agent);
        } else {
            self.parked.set_agent(pane, agent);
        }
    }

    /// Writes every opened view's tabs (diff panes left out) and the view
    /// shown into the saved state.
    pub(super) fn record_tabs(&mut self) {
        let diff: Vec<PaneId> = self.diff_panes.keys().copied().collect();
        let saved = crate::core::diff::without_panes(&self.tabs, &diff);
        self.gui_state
            .set_project_tabs(&self.target, self.project.as_deref(), &saved);
        for (view, tabs) in self.parked.iter() {
            let saved = crate::core::diff::without_panes(tabs, &diff);
            self.gui_state
                .set_project_tabs(&self.target, view.as_deref(), &saved);
        }
        self.gui_state
            .set_current_project(&self.target, self.project.as_deref());
    }

    /// Shows view `to` (a project's name, or All): the shown tabs stay
    /// open, hidden, and `to`'s come back as left (else its saved ones,
    /// else one empty pane). Nothing is detached or killed.
    pub fn switch_project(&mut self, to: View, cx: &mut Context<Self>) {
        let saved = self
            .gui_state
            .saved_project_tabs(&self.target, to.as_deref());
        let floor = self
            .gui_state
            .pane_floor(&self.target)
            .max(self.tabs.next_free());
        let leaving = self.project.clone();
        let Some(opened) = projects::switch(
            &mut self.tabs,
            &mut self.project,
            &mut self.parked,
            to,
            saved,
            floor,
        ) else {
            return;
        };
        if let Some(p) = leaving {
            let seen = projects::ended_in(&self.agents, &self.membership, &p);
            self.seen_ended.insert(p, seen);
        }
        self.maximized = None;
        for pane in opened {
            let agent = self.tabs.agent(pane);
            self.open(pane, agent, cx);
        }
        self.refresh_project_rows();
        self.refresh_badges();
        self.layout_changed(cx);
    }

    /// The agent list or the project list changed: membership, the shown
    /// project's rows and the badges follow.
    pub(super) fn refresh_membership(&mut self) {
        self.membership.update(&self.agents, &self.projects);
        self.refresh_project_rows();
        self.refresh_badges();
    }

    pub(super) fn refresh_project_rows(&mut self) {
        self.project_rows = match &self.project {
            None => Vec::new(),
            view => projects::rows_in(&self.agents, &self.membership, view),
        };
        // What is shown is seen.
        if let Some(p) = &self.project {
            let seen = projects::ended_in(&self.agents, &self.membership, p);
            self.seen_ended.insert(p.clone(), seen);
        }
    }

    pub(super) fn refresh_badges(&mut self) {
        self.badges = projects::badges(
            &self.agents,
            &self.membership,
            &self.statuses,
            &self.seen_ended,
        );
        let title = projects::view_title(&self.project);
        let badge = projects::bar_badge(&self.badges, &self.project);
        if self.project_chip.0.as_ref() != title {
            self.project_chip.0 = title.to_owned().into();
        }
        if self.project_chip.1.as_ref().map(|b| b.as_ref()) != badge.as_deref() {
            self.project_chip.1 = badge.map(Into::into);
        }
    }

    /// The titlebar picker's title and badge.
    pub fn project_chip(&self) -> &(gpui::SharedString, Option<gpui::SharedString>) {
        &self.project_chip
    }

    /// The window drew its first frame: the projects are fetched from now
    /// on (never on the cold-start path).
    pub fn first_painted(&mut self, cx: &mut Context<Self>) {
        if !self.painted {
            self.painted = true;
            self.fetch_projects(cx);
        }
    }

    /// Asks the daemon for its projects: after the first frame, once the
    /// daemon is known to have them; again on reconnect, after the GUI's
    /// own edits and when the picker opens.
    pub fn fetch_projects(&mut self, cx: &mut Context<Self>) {
        if !self.painted || !self.live || !self.has_projects() {
            return;
        }
        self.projects_gen += 1;
        let generation = self.projects_gen;
        let job = self.session.run_action(projects::ls_call());
        let epoch = self.session_epoch;
        cx.spawn(async move |this, cx| {
            let listed = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |s, cx| {
                // Another target, or a newer list asked meanwhile.
                if s.session_epoch != epoch || s.projects_gen != generation {
                    return;
                }
                match projects::ls_outcome(listed) {
                    Ok(listing) => {
                        s.projects_error = None;
                        s.daemon_stamps = listing.stamps_at_spawn;
                        s.set_projects(listing.projects, cx);
                    }
                    Err(e) => {
                        eprintln!("fleet-gui: cannot list projects: {e}");
                        s.projects_error = Some(e);
                        s.no_projects(cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Why the last `projects.ls` failed, if it did.
    pub fn projects_error(&self) -> Option<&str> {
        self.projects_error.as_deref()
    }

    /// The daemon has no projects to show (no projects workflow, or its
    /// list failed): a project view falls back to All, its tabs kept
    /// saved for later, so the window is never stuck in a view it
    /// cannot leave.
    pub(super) fn no_projects(&mut self, cx: &mut Context<Self>) {
        if self.project.is_some() {
            self.switch_project(None, cx);
            cx.notify();
        }
    }

    /// The daemon's projects arrived. A project renamed elsewhere takes
    /// its saved and open tabs along (its old name is an alias); a shown
    /// project that is gone shows All.
    pub fn set_projects(&mut self, list: Vec<Project>, cx: &mut Context<Self>) {
        let first = !self.projects_listed;
        self.projects_listed = true;
        let changed = list != self.projects;
        self.projects = list;
        let mut layout = false;
        let renames: Vec<(String, String)> = self
            .projects
            .iter()
            .flat_map(|p| p.aliases.iter().map(|a| (a.clone(), p.name.clone())))
            .collect();
        for (old, new) in renames {
            layout |= self.rename_project(&old, &new);
        }
        if let Some(p) = self.project.clone()
            && !self.projects.iter().any(|q| q.name == p)
        {
            self.switch_project(None, cx);
            layout = false;
        }
        if first || changed {
            self.refresh_membership();
        }
        self.stamp_spawns();
        if layout {
            self.layout_changed(cx);
        } else {
            self.refresh_chrome(cx);
        }
        cx.notify();
    }

    /// Project `old` is now `new`: its saved tabs, open tabs and the view
    /// shown follow. True if anything moved.
    /// Nothing moves when `new` already has tabs (saved, open or shown):
    /// they are never overwritten, and the old ones stay saved under
    /// `old`.
    pub fn rename_project(&mut self, old: &str, new: &str) -> bool {
        let saved = self.gui_state.has_project_tabs(&self.target, old);
        let parked = self.parked.get(&Some(old.to_owned())).is_some();
        let shown = self.project.as_deref() == Some(old);
        if !saved && !parked && !shown {
            return false;
        }
        let taken = self.gui_state.has_project_tabs(&self.target, new)
            || self.parked.get(&Some(new.to_owned())).is_some()
            || self.project.as_deref() == Some(new);
        if taken {
            return false;
        }
        self.gui_state.rename_project(&self.target, old, new);
        self.parked.rename(old, new);
        if shown {
            self.project = Some(new.to_owned());
        }
        if let Some(seen) = self.seen_ended.remove(old) {
            self.seen_ended.insert(new.to_owned(), seen);
        }
        true
    }

    /// The user's spawn `agent` landed: it gets `project=` once listed,
    /// unless the daemon stamped it at spawn (ADR 0144).
    pub fn stamp_later(&mut self, agent: u64) {
        self.to_stamp.insert(agent, Instant::now());
        self.stamp_spawns();
    }

    /// Stamps `project=` on the user's spawns the daemon now lists, when
    /// their folder (its real path, on this Mac) or their repository's
    /// main checkout is in a project and they have no `project` label and
    /// no parent (ADR 0140). One whose folder is in no project waits for
    /// its git facts (a worktree's main checkout) for up to
    /// [`STAMP_WAIT`]; then it is left to membership by folder.
    ///
    /// This is the fallback for an older daemon: one whose `projects.ls`
    /// says `stamps_at_spawn` stamps the user's spawns itself, and then
    /// the GUI stamps nothing (ADR 0144), as `fleet` does.
    pub(super) fn stamp_spawns(&mut self) {
        if self.to_stamp.is_empty() || !self.projects_listed {
            return;
        }
        if self.daemon_stamps {
            self.to_stamp.clear();
            return;
        }
        let local = self.target == Target::Local;
        let mut stamps = Vec::new();
        let mut done = Vec::new();
        for (id, asked) in &self.to_stamp {
            let waited = asked.elapsed() >= STAMP_WAIT;
            let Some(row) = self.agents.iter().find(|r| r.info.id == *id) else {
                if waited {
                    done.push(*id);
                }
                continue;
            };
            let cwd = if local {
                real_dir(&row.info.cwd)
            } else {
                row.info.cwd.clone()
            };
            match projects::stamp(row, &cwd, &self.projects) {
                Some(p) => {
                    stamps.push((*id, p.to_owned()));
                    done.push(*id);
                }
                None if row.info.git.is_some() || waited => done.push(*id),
                None => {}
            }
        }
        for id in done {
            self.to_stamp.remove(&id);
        }
        for (id, project) in stamps {
            let label = fleet_client::projects::PROJECT_LABEL.to_owned();
            self.session
                .set_labels(id, HashMap::from([(label, project)]), Vec::new());
        }
    }

    /// A pick of an agent (palette, ⌃Tab, Search All, sidebar row,
    /// notification, toast, ⌘J; ADR 0165): shows its project first when
    /// another one is shown, then reveals the agent there
    /// ([`Self::reveal_agent`]). Returns the pane it is in.
    pub fn reveal_in_project(&mut self, agent: u64, cx: &mut Context<Self>) -> PaneId {
        if self.projects_listed
            && let Some(view) =
                projects::reveal_view(&self.project, self.membership.project_of(agent))
        {
            self.switch_project(view, cx);
        }
        self.reveal_agent(agent, cx)
    }

    /// Runs a `projects.*` edit (Settings › Projects); the projects are
    /// listed again after it. `done` gets its outcome.
    pub fn run_project_edit(
        &mut self,
        call: fleet_proto::RunAction,
        rename: Option<(String, String)>,
        done: impl FnOnce(Result<String, String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let job = self.session.run_action(call);
        let epoch = self.session_epoch;
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { job() }).await;
            let outcome = projects::edit_outcome(result);
            let _ = this.update(cx, |s, cx| {
                if s.session_epoch != epoch {
                    return;
                }
                if outcome.is_ok() {
                    if let Some((old, new)) = &rename
                        && s.rename_project(old, new)
                    {
                        s.layout_changed(cx);
                    }
                    s.fetch_projects(cx);
                }
            });
            let _ = cx.update(|cx| done(outcome, cx));
        })
        .detach();
    }
}
