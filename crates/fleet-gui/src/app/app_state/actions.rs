//! Diff panes and workflow actions (ADR 0094).

use std::collections::HashMap;

use gpui::{AppContext, Context, Entity, px};

use crate::app::diff_pane::DiffPane;
use crate::core::layout::Dir;
use crate::core::layout::MAX_PANES;
use crate::core::session::PaneId;
use crate::core::sidebar::display_name;
use crate::core::status::AgentStatus;
use crate::core::worktree::{Actions, refresh_on};

use super::{ActionJob, AppState};

/// Diff panes and workflow actions (ADR 0094).
impl AppState {
    /// The daemon's workflow actions, as last listed.
    pub fn actions(&self) -> &Actions {
        &self.actions
    }

    /// Asks the daemon for its actions (once per connect); a daemon from
    /// before workflows hides every workflow item.
    pub fn list_actions(&mut self, cx: &mut Context<Self>) {
        let job = self.session.list_actions();
        let epoch = self.session_epoch;
        cx.spawn(async move |this, cx| {
            let listed = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |s, cx| {
                if s.session_epoch != epoch {
                    return;
                }
                match listed {
                    Ok(actions) => {
                        s.actions = actions;
                        s.fetch_projects(cx);
                        if !s.has_projects() {
                            s.no_projects(cx);
                        }
                        s.refresh_chrome(cx);
                        cx.notify();
                    }
                    Err(e) => {
                        eprintln!("fleet-gui: cannot list actions: {e}");
                        // No workflows known: no projects either.
                        s.no_projects(cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Sets the actions as if listed (tests).
    #[cfg(test)]
    pub fn set_actions(&mut self, actions: Actions) {
        self.actions = actions;
    }

    /// The diff pane in `pane`, if it is one.
    pub fn diff_pane(&self, pane: PaneId) -> Option<&Entity<DiffPane>> {
        self.diff_panes.get(&pane)
    }

    /// Show Changes for `agent_id`: focuses its diff pane (in any tab) and
    /// refreshes it, else opens one in a split beside the pane showing the
    /// agent, else beside the focused pane. `None` when no pane fits.
    pub fn show_changes(&mut self, agent_id: u64, cx: &mut Context<Self>) -> Option<PaneId> {
        let opened_at = std::time::Instant::now();
        let existing = self
            .diff_panes
            .iter()
            .find(|(_, v)| v.read(cx).agent_id == agent_id)
            .map(|(p, v)| (*p, v.clone()));
        if let Some((pane, view)) = existing {
            if let Some(tab) = self.tabs.tab_of(pane) {
                self.select_tab(tab, cx);
            }
            self.set_focused(pane, cx);
            view.update(cx, |v, cx| v.refresh(cx));
            return Some(pane);
        }
        let layout = self.tabs.layout();
        let beside = layout
            .panes()
            .into_iter()
            .find(|p| layout.agent(*p) == Some(agent_id))
            .unwrap_or(self.tabs.focused());
        let Some(pane) = self.tabs.split_toward(beside, Dir::Right) else {
            self.show_error(
                format!("No room for the changes: a tab holds {MAX_PANES} panes at most"),
                cx,
            );
            return None;
        };
        self.maximized = None;
        let name = self
            .agents
            .iter()
            .find(|r| r.info.id == agent_id)
            .map_or_else(|| format!("agent {agent_id}"), |r| display_name(&r.info));
        let config = self.pane_config();
        let font = crate::app::fonts::terminal_font(&config.font_family, cx);
        let session = self.session.clone();
        let view = cx.new(|cx| {
            let mut v = DiffPane::new(agent_id, name, session, font, px(config.font_size), cx);
            v.opened_at = Some(opened_at);
            v.refresh(cx);
            v
        });
        self.diff_panes.insert(pane, view);
        self.layout_changed(cx);
        Some(pane)
    }

    /// A Run Action… result's view (diff, table or text) in a split beside
    /// the focused pane, which refreshes by running `call` again. `None`
    /// when no pane fits.
    pub fn open_view(
        &mut self,
        call: fleet_proto::RunAction,
        title: String,
        result: fleet_proto::ActionResult,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let Some(pane) = self.tabs.split_toward(self.tabs.focused(), Dir::Right) else {
            self.show_error(
                format!("No room for the result: a tab holds {MAX_PANES} panes at most"),
                cx,
            );
            return None;
        };
        self.maximized = None;
        let config = self.pane_config();
        let font = crate::app::fonts::terminal_font(&config.font_family, cx);
        let session = self.session.clone();
        let view = cx.new(|cx| {
            DiffPane::for_view(call, title, result, session, font, px(config.font_size), cx)
        });
        self.diff_panes.insert(pane, view);
        self.layout_changed(cx);
        Some(pane)
    }

    /// The session's job running `call` (Run Action…, the New agent
    /// sheet's worktree, Archive Worktree…).
    pub fn run_action_job(&self, call: fleet_proto::RunAction) -> ActionJob {
        self.session.run_action(call)
    }

    /// The New agent sheet's "New worktree" starts checked on this target.
    pub fn new_worktree_remembered(&self) -> bool {
        self.gui_state.new_worktree.contains(&self.target_key())
    }

    /// Remembers "New worktree" for this target.
    pub fn remember_new_worktree(&mut self, on: bool, cx: &mut Context<Self>) {
        let key = self.target_key();
        let changed = if on {
            self.gui_state.new_worktree.insert(key)
        } else {
            self.gui_state.new_worktree.remove(&key)
        };
        if changed {
            self.schedule_save(cx);
        }
    }

    /// `dir` as a spawn gets it (`~` expanded for a local daemon).
    pub fn expand_dir(&self, dir: &str) -> String {
        self.expand(dir)
    }

    /// A diff pane on `view` beside the focused pane, as Show Changes
    /// opens one but with no daemon call (`gui_diff_open_ns`).
    pub(in crate::app) fn bench_open_diff(
        &mut self,
        view: &fleet_proto::DiffView,
        at: std::time::Instant,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let pane = self.tabs.split_toward(self.tabs.focused(), Dir::Right)?;
        let config = self.pane_config();
        let font = crate::app::fonts::terminal_font(&config.font_family, cx);
        let session = self.session.clone();
        let diff = cx.new(|cx| {
            let mut v = DiffPane::new(0, "fixture".into(), session, font, px(config.font_size), cx);
            v.opened_at = Some(at);
            v.show_view(view, cx);
            v
        });
        self.diff_panes.insert(pane, diff);
        self.layout_changed(cx);
        Some(pane)
    }

    /// `pane` is about to show a terminal: a diff pane there goes, and an
    /// empty terminal pane takes its place.
    pub(super) fn terminal_in(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if self.diff_panes.remove(&pane).is_some() {
            self.open(pane, None, cx);
        }
    }

    /// Shown diff panes refresh once when their agent turns waiting, done
    /// or ended (`now` is the new statuses).
    pub(super) fn refresh_diffs_on(
        &mut self,
        now: &HashMap<u64, AgentStatus>,
        cx: &mut Context<Self>,
    ) {
        if self.diff_panes.is_empty() {
            return;
        }
        let shown = self.tabs.layout().panes();
        for (pane, view) in &self.diff_panes {
            if !shown.contains(pane) || self.maximized.is_some_and(|m| m != *pane) {
                continue;
            }
            let id = view.read(cx).agent_id;
            let before = self.statuses.get(&id).copied();
            if refresh_on(before, now.get(&id).copied()) {
                view.update(cx, |v, cx| v.refresh(cx));
            }
        }
    }
}
