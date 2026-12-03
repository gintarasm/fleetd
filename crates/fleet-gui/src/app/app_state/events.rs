//! The session's events, the status refresh and asking to notify.

use std::time::Instant;

use gpui::{App, Context, Entity};

use crate::app::pane_view::PaneView;
use crate::app::sidebar_view::program_name;
use crate::core::feedback::{self};
use crate::core::graph_panel::GRAPH_PANEL_PANE;
use crate::core::needs_you::next_after;
use crate::core::pane_sync::{Action, PaneSnap, changes_layout};
use crate::core::peek::PEEK_PANE;
use crate::core::projects::{self};
use crate::core::row_preview::only_activity_changed;
use crate::core::session::{ConnState, PaneId, UiEvent, restart_failure_text};
use crate::core::sidebar::tilde;
use crate::core::state::{MAX_RECENT_COMMANDS, MAX_RECENT_DIRS, push_recent};
use crate::core::status::{
    AgentStatus, NotifyAuth, alert_text, live_report, notify_auth_notice, statuses, withdrawals,
};
use crate::core::toasts::ErrorKind;

use super::{AppState, lock, unix_ms};

impl AppState {
    pub(super) fn apply_events(&mut self, batch: Vec<UiEvent>, cx: &mut Context<Self>) {
        let mut status = false;
        let mut chrome = false;
        let mut layout = false;
        for event in batch {
            match event {
                UiEvent::AgentsChanged => {
                    let rows = self.session.agents();
                    // Output alone is drawn on the next one-second tick
                    // (issue #41): a printing agent's row redraws at most
                    // once a second.
                    let quiet = only_activity_changed(&self.agents, &rows);
                    let before = std::mem::replace(&mut self.agents, rows);
                    self.refresh_role_chips();
                    if !quiet {
                        // A question changes only with a report.
                        self.refresh_questions();
                        // Membership only when what it is computed from
                        // changed; ended agents and statuses move badges.
                        if projects::inputs_changed(&before, &self.agents) {
                            self.membership.update(&self.agents, &self.projects);
                        }
                        self.refresh_badges();
                        self.stamp_spawns();
                    }
                    // The rows' output previews are new either way.
                    self.refresh_project_rows();
                    if self.live {
                        let exited = feedback::newly_exited(&before, &self.agents);
                        let ids: Vec<u64> = exited.iter().map(|n| n.agent_id).collect();
                        self.show_exits(exited, cx);
                        self.close_finished_later(&ids, cx);
                    }
                    let agents = &self.agents;
                    self.bells
                        .retain(|id| agents.iter().any(|r| r.info.id == *id));
                    self.titles
                        .retain(|id, _| agents.iter().any(|r| r.info.id == *id));
                    if self.session.listed() {
                        self.new_children.observe(
                            &self.agents,
                            &self.session.replaced(),
                            Instant::now(),
                        );
                    }
                    let pending = self.session.pending_spawns();
                    if pending != self.pending_spawns {
                        self.pending_spawns = pending;
                        chrome = true;
                        cx.notify();
                    }
                    status = true;
                    if self.live {
                        crate::app::bench::agents_listed();
                        crate::app::snapshot::agents_listed();
                        if self.session.listed() {
                            layout |= self.follow_list(cx);
                        }
                    }
                    if !quiet {
                        chrome = true;
                        cx.notify();
                    }
                }
                UiEvent::MessageEdgesChanged => {
                    self.message_edges = self.session.message_edges();
                    cx.notify();
                }
                UiEvent::PaneChanged(PEEK_PANE) => {
                    if let Some((_, view)) = &self.peek {
                        view.update(cx, |_, cx| cx.notify());
                    }
                }
                UiEvent::PaneChanged(GRAPH_PANEL_PANE) => {
                    if let Some((_, view)) = &self.graph_panel {
                        view.update(cx, |_, cx| cx.notify());
                    }
                }
                UiEvent::PaneChanged(pane) => {
                    let Some(view) = self.panes.get(&pane).cloned() else {
                        continue;
                    };
                    layout |= self.adopt_shown_agent(pane, &view, cx);
                    let (agent, title, rang, copied) = {
                        let mut model = lock(view.read(cx).model_handle());
                        (
                            model.agent_id(),
                            model.title(),
                            model.take_bell(),
                            model.take_clipboard(),
                        )
                    };
                    if let Some(text) = copied {
                        self.agent_copied(agent, text, cx);
                    }
                    if rang {
                        view.update(cx, |v, cx| v.flash(cx));
                        if let Some(id) = agent
                            && !(self.window_active && pane == self.tabs.focused())
                        {
                            status |= self.bells.insert(id);
                        }
                    }
                    if let Some(id) = agent {
                        let changed = match title {
                            Some(t) => self.titles.insert(id, t.clone()).as_ref() != Some(&t),
                            None => self.titles.remove(&id).is_some(),
                        };
                        if changed {
                            cx.notify();
                        }
                    }
                    view.update(cx, |_, cx| cx.notify());
                }
                UiEvent::AgentRemoved {
                    agent_id,
                    replaced_by,
                } => {
                    if let Some(new) = replaced_by {
                        for view in self.diff_panes.values() {
                            view.update(cx, |v, _| {
                                if v.agent_id == agent_id {
                                    v.agent_id = new;
                                }
                            });
                        }
                    }
                    layout |= self.follow_removed(agent_id, replaced_by, cx);
                    self.observers_follow_removed(agent_id, replaced_by, cx);
                }
                UiEvent::LaunchDropped(pane) => self.launch_dropped(pane, cx),
                UiEvent::Connection(state) => {
                    self.reconnect_at = match state {
                        ConnState::Disconnected { retry_in } => Some(Instant::now() + retry_in),
                        _ => None,
                    };
                    if state == ConnState::Connected {
                        self.refresh_update_available(cx);
                        self.list_actions(cx);
                    }
                    if state == ConnState::Connected && self.toasts.clear_connection_error() {
                        cx.notify();
                    }
                    chrome = true;
                }
                UiEvent::ConnectionError(e) => {
                    eprintln!("fleet-gui: {e}");
                    self.toasts.push_error(e, ErrorKind::Connection);
                    cx.notify();
                }
                UiEvent::DaemonRestarted(outcome) => {
                    self.updating = self.session.restart_pending();
                    // The new daemon may be older or newer than the disk again.
                    self.refresh_update_available(cx);
                    // Success is good news: a neutral toast. Ended agents
                    // make it a problem: the error toast.
                    if outcome.is_success() {
                        eprintln!("fleet-gui: {outcome}");
                        self.show_notice(outcome.to_string(), cx);
                    } else {
                        self.show_error(outcome.to_string(), cx);
                    }
                    chrome = true;
                }
                UiEvent::DaemonRestartFailed(reason) => {
                    self.updating = self.session.restart_pending();
                    self.show_error(restart_failure_text(&reason), cx);
                    chrome = true;
                }
                UiEvent::Notice(text) => self.show_notice(text, cx),
                UiEvent::Error(e) => self.show_error(e, cx),
                UiEvent::LaunchFailed { pane, text } => {
                    // Only that pane stops saying "starting…". Should its
                    // spawn land after all, the pane still adopts its
                    // agent; after a failed restart it attaches to a
                    // successor it is told of.
                    self.pane_sync.launch_failed(pane);
                    self.show_error(text, cx);
                    chrome = true;
                }
            }
        }
        if status {
            self.refresh_status(cx);
        }
        if layout {
            self.layout_changed(cx);
        } else if chrome {
            self.refresh_chrome(cx);
        }
    }

    /// The layout follows the agent a pane shows when it changed under it
    /// (a spawn landed), except while an attach the user asked for is on
    /// its way. True if the layout changed.
    fn adopt_shown_agent(
        &mut self,
        pane: PaneId,
        view: &Entity<PaneView>,
        cx: &mut Context<Self>,
    ) -> bool {
        let shown = lock(view.read(cx).model_handle()).agent_id();
        let actions = self.pane_sync.adopt(pane, self.pane_agent(pane), shown);
        self.apply_sync(actions, cx)
    }

    /// `old` was removed, restarted as `new` if set: every pane showing it
    /// shows `new` (attaching unless it started `new` itself) or becomes
    /// empty. True if the layout changed.
    fn follow_removed(&mut self, old: u64, new: Option<u64>, cx: &mut Context<Self>) -> bool {
        let panes = self.pane_snaps(cx);
        let actions = self.pane_sync.follow_removed(old, new, &panes);
        self.apply_sync(actions, cx)
    }

    /// `old` was removed, restarted as `new` if set: the peek and the
    /// graph's terminal panel showing it show `new` on their connection,
    /// or close with none (issue #244).
    fn observers_follow_removed(&mut self, old: u64, new: Option<u64>, cx: &mut Context<Self>) {
        let peek = self.peek.as_ref().is_some_and(|(id, _)| *id == old);
        let panel = self.graph_panel.as_ref().is_some_and(|(id, _)| *id == old);
        match new {
            Some(new) => {
                if peek && let Some((id, _)) = &mut self.peek {
                    *id = new;
                    self.session.attach(PEEK_PANE, new);
                }
                if panel && let Some((id, _)) = &mut self.graph_panel {
                    *id = new;
                    self.session.attach(GRAPH_PANEL_PANE, new);
                }
                if peek || panel {
                    cx.notify();
                }
            }
            None => {
                if peek {
                    self.close_peek(cx);
                }
                if panel {
                    self.close_graph_panel(cx);
                }
            }
        }
    }

    /// `pane`'s connection dropped before its spawn or restart was
    /// answered: it shows the agent the layout names (the successor, if a
    /// restart was announced meanwhile; else the old agent, until one is).
    fn launch_dropped(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if !self.panes.contains_key(&pane) {
            return;
        }
        let actions = self.pane_sync.launch_dropped(pane, self.pane_agent(pane));
        self.apply_sync(actions, cx);
        self.refresh_chrome(cx);
        cx.notify();
    }

    /// After a list: panes follow restarts they missed, and a pane whose
    /// agent the node neither lists nor replaced becomes empty (see
    /// [`PaneSync::follow_list`]). True if the layout changed.
    fn follow_list(&mut self, cx: &mut Context<Self>) -> bool {
        let panes = self.pane_snaps(cx);
        let agents = &self.agents;
        let actions = self.pane_sync.follow_list(
            &panes,
            |id| agents.iter().any(|r| r.info.id == id),
            &self.session.replaced(),
            self.session.lists(),
        );
        self.apply_sync(actions, cx)
    }

    /// Every pane, in any tab: its layout agent and its grid.
    fn pane_snaps(&self, cx: &App) -> Vec<PaneSnap> {
        let mut panes = self.tabs.panes();
        panes.extend(self.parked.panes());
        panes
            .into_iter()
            .map(|pane| PaneSnap {
                pane,
                layout: self.pane_agent(pane),
                view: self.panes.get(&pane).map(|v| {
                    let m = lock(v.read(cx).model_handle());
                    (m.state(), m.agent_id())
                }),
            })
            .collect()
    }

    /// Applies [`PaneSync`]'s actions in order. True if the layout changed.
    fn apply_sync(&mut self, actions: Vec<Action>, cx: &mut Context<Self>) -> bool {
        let changed = changes_layout(&actions);
        for action in actions {
            match action {
                Action::Replace { old, new } => {
                    self.tabs.replace_agent(old, new);
                    self.parked.replace_agent(old, new);
                }
                Action::Show(pane, agent) => self.set_pane_agent(pane, Some(agent)),
                Action::Attach(pane, agent) => self.session.attach(pane, agent),
                Action::Empty(pane) => {
                    self.set_pane_agent(pane, None);
                    self.open(pane, None, cx);
                }
                Action::Spawned(agent) => self.stamp_later(agent),
                Action::RecordRecent { dir, command } => {
                    let target = self.target.to_string();
                    if let Some(dir) = dir {
                        let dirs = self
                            .gui_state
                            .recent_dirs
                            .entry(target.clone())
                            .or_default();
                        push_recent(dirs, dir, MAX_RECENT_DIRS);
                    }
                    if let Some(line) = command {
                        let commands = self.gui_state.recent_commands.entry(target).or_default();
                        push_recent(commands, line, MAX_RECENT_COMMANDS);
                    }
                }
            }
        }
        changed
    }

    /// Takes the session's agent list if it arrived before its event was
    /// applied (the window's first frame then draws it).
    pub fn sync_agents(&mut self) {
        if self.live && self.session.listed() {
            self.agents = self.session.agents();
            self.refresh_role_chips();
            self.refresh_questions();
            self.refresh_membership();
            crate::app::bench::agents_listed();
            crate::app::snapshot::agents_listed();
        }
    }

    pub fn has_agents(&self) -> bool {
        !self.agents.is_empty()
    }

    /// Once a second: the reconnect countdown, and statuses that age
    /// (working turns quiet).
    pub fn tick(&mut self, cx: &mut Context<Self>) {
        if self.reconnect_at.is_some() {
            self.refresh_chrome(cx);
        }
        self.refresh_status(cx);
    }

    /// Recomputes the statuses (ADR 0042); on a change redraws, and sends
    /// the notifications it calls for while the window is not focused (if
    /// they are on).
    pub fn refresh_status(&mut self, cx: &mut Context<Self>) {
        let now = statuses(&self.agents, &self.bells, unix_ms());
        let alerts = self.alerts.update(&now);
        self.since.update(&now, unix_ms());
        if now != self.statuses {
            let gone = withdrawals(&self.statuses, &now);
            crate::app::attention::withdraw(&self.target.to_string(), &gone, cx);
            self.refresh_diffs_on(&now, cx);
            self.statuses = now;
            self.refresh_badges();
            self.refresh_chrome(cx);
            cx.notify();
        }
        if !self.config.notifications || (self.window_active && self.window.is_some()) {
            return;
        }
        for (id, status) in alerts {
            let Some(row) = self.agents.iter().find(|r| r.info.id == id) else {
                continue;
            };
            let name = self
                .titles
                .get(&id)
                .filter(|t| !t.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| program_name(&row.info.program));
            let cwd = tilde(&row.info.cwd, &self.home);
            let detail = match status {
                AgentStatus::NeedsYou if !row.last_line.trim().is_empty() => row.last_line.trim(),
                _ => cwd.as_str(),
            };
            let (title, mut body) = alert_text(&name, status, row.info.exit_code, detail);
            // What the agent said about itself beats its last line.
            if let Some(r) = live_report(&row.info) {
                body = if r.message.is_empty() {
                    cwd.clone()
                } else {
                    r.message.clone()
                };
            }
            crate::app::attention::post(&self.target.to_string(), id, &title, &body, cx);
        }
    }

    /// The agent "Next agent that needs you" goes to from `current`
    /// (ADR 0100): the next of those that need you, longest waiting
    /// first, then the failed ones; `None` when there are none.
    pub fn next_needing_you(&self, current: Option<u64>) -> Option<u64> {
        next_after(&self.since.queue(), current)
    }

    /// Agents that need you, for the Dock badge and the menu bar.
    pub fn needs_you_count(&self) -> usize {
        crate::core::status::needs_you_count(&self.statuses)
    }

    /// The window gained or lost focus (or closed).
    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.window_active = active;
        self.see_focused(cx);
    }

    /// A bell in the focused pane is seen once the window is active, and
    /// the agent's notification is withdrawn (#242).
    pub(super) fn see_focused(&mut self, cx: &mut Context<Self>) {
        if !self.window_active {
            return;
        }
        let Some(id) = self.tabs.agent(self.tabs.focused()) else {
            return;
        };
        crate::app::attention::withdraw(&self.target.to_string(), &[id], cx);
        if self.bells.remove(&id) {
            self.refresh_status(cx);
        }
    }

    /// Turns notifications on or off and saves it to `config.toml`.
    pub fn toggle_notifications(&mut self, cx: &mut Context<Self>) {
        let on = !self.config.notifications;
        self.config.notifications = on;
        if let Err(e) = crate::core::config::save_notifications(&self.state_dir, on) {
            self.toasts.push_error(
                format!("cannot save notifications setting: {e}"),
                ErrorKind::Plain,
            );
        }
        self.notifications_turned(on, cx);
        cx.notify();
    }

    /// Notifications were turned on (ask macOS) or off (forget its answer).
    pub(super) fn notifications_turned(&mut self, on: bool, cx: &mut Context<Self>) {
        self.notify_auth = None;
        if on {
            self.ask_to_notify(cx);
        }
    }

    /// Asks macOS whether fleetd may notify; a refusal, or a run outside
    /// the app bundle, is shown as a notice and next to the Settings
    /// toggle (#243, ADR 0159).
    pub(super) fn ask_to_notify(&mut self, cx: &mut Context<Self>) {
        let answer = (self.authorizer)(cx);
        cx.spawn(async move |this, cx| {
            if let Ok(auth) = answer.recv().await {
                let _ = this.update(cx, |s, cx| s.notify_answered(auth, cx));
            }
        })
        .detach();
    }

    fn notify_answered(&mut self, auth: NotifyAuth, cx: &mut Context<Self>) {
        // Turned off again before macOS answered.
        if !self.config.notifications {
            return;
        }
        self.notify_auth = Some(auth);
        match notify_auth_notice(auth) {
            Some(text) => self.show_notice(text.to_owned(), cx),
            None => cx.notify(),
        }
    }

    /// Why notifications that are on cannot be shown, if macOS said so
    /// (for the Settings toggle).
    pub fn notifications_notice(&self) -> Option<&'static str> {
        self.notify_auth.and_then(notify_auth_notice)
    }

    /// Replaces how macOS is asked to let fleetd notify (tests).
    #[cfg(test)]
    pub fn set_authorizer(&mut self, authorizer: crate::app::attention::Authorizer) {
        self.authorizer = authorizer;
    }
}
