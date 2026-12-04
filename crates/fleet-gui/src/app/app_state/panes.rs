//! Pane chrome, saving, focus, splits, tabs and showing agents in panes.

use std::time::Instant;

use fleet_client::names::name_of;
use gpui::{App, Context};

use crate::app::pane_view::PaneChrome;
use crate::app::sidebar_view::{TabMark, TabMarks, program_name};
use crate::core::drag_drop::DropAction;
use crate::core::ended::run_time;
use crate::core::feedback::{self};
use crate::core::git;
use crate::core::layout::{Axis, Dir, SplitId};
use crate::core::pane::PaneState;
use crate::core::session::PaneId;
use crate::core::sidebar::{ended, tilde};
use crate::core::status::{DotFill, dot_fill};
use crate::core::style::chrome;
use crate::core::target::Target;
use crate::core::toasts::ErrorKind;
use crate::core::worktree::can_show_changes;

use super::{AppState, SAVE_DEBOUNCE, lock};

impl AppState {
    /// Tells each pane its number, agent and connection facts.
    pub(super) fn refresh_chrome(&mut self, cx: &mut Context<Self>) {
        let reconnect_in = self
            .reconnect_at
            .map(|at| at.saturating_duration_since(Instant::now()));
        let drawn = if self.maximized.is_some() {
            1
        } else {
            self.tabs.layout().panes().len()
        };
        let dims = feedback::dims(self.config.focus_mode, drawn);
        let no_agents = self.live && self.session.listed() && self.agents.is_empty();
        // Every tab's panes: a hidden one is right when its tab is shown.
        let shown = self.tabs.active();
        let every_tab: Vec<_> = (0..self.tabs.len())
            .flat_map(|t| {
                let layout = self.tabs.tab_layout(t).expect("tab in range");
                let focused = self.tabs.tab_focused(t);
                let panes = layout.panes().into_iter().enumerate();
                panes.map(move |(i, pane)| (t, i, pane, focused == Some(pane)))
            })
            .collect();
        for (t, i, pane, focused) in every_tab {
            let agent = self.tabs.agent(pane);
            let row = agent.and_then(|id| self.agents.iter().find(|r| r.info.id == id));
            let chrome = PaneChrome {
                number: i + 1,
                has_agent: agent.is_some(),
                agent_ended: row.is_some_and(ended),
                program: match (row, agent) {
                    (Some(r), _) => Some(program_name(&r.info.program)),
                    (None, Some(id)) => Some(format!("agent {id}")),
                    (None, None) => None,
                },
                cwd: row.map(|r| tilde(&r.info.cwd, &self.home)),
                git: row.and_then(|r| git::header_text(&r.info)),
                name: row.and_then(|r| name_of(&r.info)).map(str::to_owned),
                role: row
                    .and_then(|r| crate::core::roles::role_of(&r.info))
                    .map(str::to_owned),
                link_dir: row
                    .filter(|_| self.target == Target::Local)
                    .map(|r| r.info.cwd.clone()),
                starting: self.pane_sync.is_starting(pane),
                reconnect_in,
                focused,
                maximized: t == shown && self.maximized == Some(pane),
                dims,
                status: agent.and_then(|id| self.statuses.get(&id).copied()),
                status_fill: row
                    .zip(agent.and_then(|id| self.statuses.get(&id)))
                    .map_or(DotFill::Hollow, |(r, s)| dot_fill(&r.info, *s)),
                agent,
                agent_emoji: self.config.agent_emoji,
                local: self.target == Target::Local,
                no_agents,
                run_time: row.and_then(|r| run_time(r.info.created_unix_ms, r.info.exited_unix_ms)),
                question: agent.and_then(|id| self.question_of(id).cloned()),
                answer_sent: agent
                    .zip(agent.and_then(|id| self.question_of(id)))
                    .and_then(|(id, q)| self.answer_sent(id, q.id).cloned()),
                show_changes: row.is_some_and(|r| can_show_changes(&r.info, &self.actions)),
            };
            if let Some(view) = self.panes.get(&pane) {
                view.update(cx, |v, cx| v.set_chrome(chrome, cx));
            }
        }
    }

    /// The layout changed: redraw, and save it after [`SAVE_DEBOUNCE`].
    pub(super) fn layout_changed(&mut self, cx: &mut Context<Self>) {
        // Unconnected, the layout is a placeholder: the target's saved one stays.
        if self.live {
            self.record_tabs();
            self.schedule_save(cx);
        }
        self.refresh_chrome(cx);
        self.see_focused(cx);
        cx.notify();
    }

    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| {
                let failing = s.save_failing;
                s.save_now();
                if s.save_failing && !failing {
                    cx.notify();
                }
            });
        }));
    }

    /// Writes the saved state if it changed (also at quit). A failure
    /// shows in the error toast, once until a save works again.
    pub fn save_now(&mut self) {
        // A `--snapshot` launch saves nothing (ADR 0193).
        if !std::mem::take(&mut self.dirty) || crate::app::snapshot::active() {
            return;
        }
        match self.gui_state.save(&self.state_dir) {
            Ok(()) => self.save_failing = false,
            Err(e) => {
                let text = format!("cannot save the GUI state: {e}");
                eprintln!("fleet-gui: {text}");
                if !std::mem::replace(&mut self.save_failing, true) {
                    self.toasts.push_error(text, ErrorKind::Plain);
                }
            }
        }
    }

    pub fn set_focused(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let known = self.panes.contains_key(&pane) || self.diff_panes.contains_key(&pane);
        if known && self.tabs.set_focused(pane) {
            // Focus moving elsewhere restores the split view.
            if self.maximized.is_some_and(|m| m != pane) {
                self.maximized = None;
            }
            self.refresh_chrome(cx);
            self.see_focused(cx);
            cx.notify();
        }
    }

    pub fn maximized(&self) -> Option<PaneId> {
        self.maximized
    }

    /// Maximizes the focused pane, or restores the split view.
    pub fn toggle_maximize(&mut self, cx: &mut Context<Self>) {
        self.maximized = match self.maximized {
            Some(_) => None,
            None if self.tabs.layout().panes().len() > 1 => Some(self.tabs.focused()),
            None => None,
        };
        cx.notify();
    }

    /// How each agent's tab relates to the panes: one entry per pane, on
    /// the stack, so a frame no longer builds a map (#147).
    pub fn tab_marks(&self) -> TabMarks {
        let mut marks = TabMarks::default();
        let layout = self.tabs.layout();
        for pane in layout.panes() {
            if let Some(id) = layout.agent(pane) {
                let mark = if pane == self.tabs.focused() {
                    TabMark::Focused
                } else {
                    TabMark::Shown
                };
                marks.set(id, mark);
            }
        }
        marks
    }

    /// Splits the focused pane; the new, empty pane gets the focus. `None`
    /// at [`MAX_PANES`].
    pub fn split(&mut self, axis: Axis, cx: &mut Context<Self>) -> Option<PaneId> {
        let new = self.tabs.split(axis)?;
        self.maximized = None;
        self.open(new, None, cx);
        self.layout_changed(cx);
        Some(new)
    }

    /// Moves `split`'s divider to `at` (pixels along its axis, in a
    /// `w` × `h` pane area), every pane keeping [`chrome::PANE_MIN`].
    pub fn move_divider(
        &mut self,
        split: SplitId,
        at: f32,
        w: f32,
        h: f32,
        cx: &mut Context<Self>,
    ) {
        if self
            .tabs
            .layout_mut()
            .move_divider(split, at, w, h, chrome::PANE_MIN)
        {
            self.layout_changed(cx);
        }
    }

    /// Evens `split` again (a double-click on its divider).
    pub fn reset_divider(&mut self, split: SplitId, cx: &mut Context<Self>) {
        if self.tabs.layout_mut().reset_divider(split) {
            self.layout_changed(cx);
        }
    }

    /// Closes the focused pane, detaching its agent (never killing it).
    /// The last pane stays, empty.
    pub fn close_focused(&mut self, cx: &mut Context<Self>) {
        let agent = self.tabs.agent(self.tabs.focused());
        let Some(pane) = self.tabs.close_focused() else {
            return;
        };
        let next = self.tabs.focused();
        if let Some(id) = agent {
            self.closed.push(id);
        }
        if self.diff_panes.remove(&pane).is_none() {
            self.session.close_pane(pane);
        }
        self.panes.remove(&pane);
        self.maximized = None;
        self.forget_pending(pane);
        if next == pane {
            // The last pane: a fresh, empty connection in its place.
            self.open(pane, None, cx);
        }
        self.layout_changed(cx);
    }

    /// ⌘⇧T: the agent of the pane closed last that is still listed, in
    /// the focused pane if it is empty, else in a new split. `None` when
    /// there is none or no pane fits (it then stays to reopen).
    pub fn reopen_closed(&mut self, cx: &mut Context<Self>) -> Option<PaneId> {
        if !self.session.listed() {
            return None;
        }
        let agents = &self.agents;
        let id = self
            .closed
            .pop(|id| agents.iter().any(|r| r.info.id == id))?;
        let pane = self.tabs.focused();
        if self.tabs.agent(pane).is_none() && !self.pane_sync.is_starting(pane) {
            self.show_agent(id, cx);
            return Some(pane);
        }
        let new = self.open_in_new_split(id, cx);
        if new.is_none() {
            self.closed.push(id);
        }
        new
    }

    /// A new tab right of the shown one, with one empty pane, shown and
    /// focused. `None` at [`MAX_TABS`](crate::core::tabs::MAX_TABS).
    pub fn new_tab(&mut self, cx: &mut Context<Self>) -> Option<PaneId> {
        let pane = self.tabs.new_tab()?;
        self.maximized = None;
        self.open(pane, None, cx);
        self.layout_changed(cx);
        Some(pane)
    }

    /// Closes tab `i`, detaching its panes' agents (never killing them);
    /// ⌘⇧T reopens them, last pane first. The last tab stays.
    pub fn close_tab(&mut self, i: usize, cx: &mut Context<Self>) {
        let shown = i == self.tabs.active();
        let agents: Vec<u64> = match self.tabs.tab_layout(i) {
            Some(l) => l.panes().into_iter().filter_map(|p| l.agent(p)).collect(),
            None => return,
        };
        let Some(panes) = self.tabs.close_tab(i) else {
            return;
        };
        for id in agents {
            self.closed.push(id);
        }
        for pane in panes {
            self.panes.remove(&pane);
            if self.diff_panes.remove(&pane).is_some() {
                continue;
            }
            self.session.close_pane(pane);
            self.forget_pending(pane);
        }
        if shown {
            self.maximized = None;
        }
        self.layout_changed(cx);
    }

    /// Shows tab `i` (0-based); `true` if that changed the shown tab.
    pub fn select_tab(&mut self, i: usize, cx: &mut Context<Self>) -> bool {
        let changed = self.tabs.select(i);
        self.tab_shown(changed, cx)
    }

    /// Shows the next tab, wrapping around.
    pub fn next_tab(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self.tabs.select_next();
        self.tab_shown(changed, cx)
    }

    /// Shows the previous tab, wrapping around.
    pub fn prev_tab(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self.tabs.select_prev();
        self.tab_shown(changed, cx)
    }

    /// Another tab is shown: no pane is maximized, and which is shown is saved.
    fn tab_shown(&mut self, changed: bool, cx: &mut Context<Self>) -> bool {
        if changed {
            self.maximized = None;
            self.layout_changed(cx);
        }
        changed
    }

    /// The pane `n` (1-based, reading order).
    pub fn pane_by_number(&self, n: usize) -> Option<PaneId> {
        self.tabs.layout().panes().get(n.checked_sub(1)?).copied()
    }

    pub fn neighbour(&self, dir: Dir) -> Option<PaneId> {
        let tabs = &self.tabs;
        tabs.layout().neighbour(tabs.focused(), dir, 1.0, 1.0)
    }

    /// Shows `agent_id` in the focused pane (attaching again if the pane
    /// is meant to show it but does not, for example after a failed spawn).
    pub fn show_agent(&mut self, agent_id: u64, cx: &mut Context<Self>) {
        let pane = self.tabs.focused();
        self.terminal_in(pane, cx);
        if self.tabs.agent(pane) == Some(agent_id) && self.pane_shows(pane, agent_id, cx) {
            return;
        }
        self.pane_sync.request(pane, agent_id);
        self.tabs.set_agent(pane, Some(agent_id));
        self.session.attach(pane, agent_id);
        self.layout_changed(cx);
    }

    /// The graph's ⏎ or click (spec §7), and through [`Self::reveal_in_project`]
    /// every other pick of an agent (ADR 0165): focuses a pane already
    /// showing `agent_id` (in any tab, selecting it), else shows it in the
    /// focused pane. Returns the pane it is in.
    pub fn reveal_agent(&mut self, agent_id: u64, cx: &mut Context<Self>) -> PaneId {
        if let Some((tab, pane)) = crate::core::graph::pane_showing(&self.tabs, agent_id) {
            self.select_tab(tab, cx);
            self.set_focused(pane, cx);
        }
        self.show_agent(agent_id, cx);
        self.tabs.focused()
    }

    /// `pane`'s grid shows `agent_id`, live or exited.
    fn pane_shows(&self, pane: PaneId, agent_id: u64, cx: &App) -> bool {
        self.panes.get(&pane).is_some_and(|v| {
            let m = lock(v.read(cx).model_handle());
            m.agent_id() == Some(agent_id)
                && matches!(m.state(), PaneState::Live | PaneState::Exited(_))
        })
    }

    /// Closes `pane` (in whichever tab) because its agent `id` finished
    /// cleanly (ADR 0194), detaching it as Close Pane does; ⌘⇧T reopens
    /// it. A tab's last pane stays, empty. False for an unknown pane.
    pub(super) fn close_pane_of_finished(
        &mut self,
        pane: PaneId,
        id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next) = self.tabs.close_pane(pane) else {
            return false;
        };
        self.closed.push(id);
        if self.diff_panes.remove(&pane).is_none() {
            self.session.close_pane(pane);
        }
        self.panes.remove(&pane);
        if self.maximized == Some(pane) {
            self.maximized = None;
        }
        self.forget_pending(pane);
        if next == pane {
            // A tab's last pane: a fresh, empty connection in its place.
            self.open(pane, None, cx);
        }
        true
    }

    /// Drops what was on its way into `pane`.
    fn forget_pending(&mut self, pane: PaneId) {
        self.pane_sync.forget(pane);
    }

    /// Splits the focused pane to the right and shows `agent_id` there.
    pub fn open_in_new_split(&mut self, agent_id: u64, cx: &mut Context<Self>) -> Option<PaneId> {
        self.open_beside(self.tabs.focused(), Dir::Right, agent_id, cx)
    }

    /// Splits `pane`, the new pane on its `dir` side showing `agent_id`
    /// and focused. `None` at [`MAX_PANES`] or for an unknown pane.
    fn open_beside(
        &mut self,
        pane: PaneId,
        dir: Dir,
        agent_id: u64,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let new = self.tabs.split_toward(pane, dir)?;
        self.maximized = None;
        self.tabs.set_agent(new, Some(agent_id));
        self.open(new, Some(agent_id), cx);
        self.layout_changed(cx);
        Some(new)
    }

    /// Carries out a drag and drop (ADR 0059). The pane the agent or the
    /// pane lands in gets the focus, and is returned; `None` if nothing
    /// changed (a pane or split gone meanwhile, or no room for a pane).
    pub fn drop_on(&mut self, action: DropAction, cx: &mut Context<Self>) -> Option<PaneId> {
        match action {
            DropAction::Show { pane, agent } => {
                if !self.panes.contains_key(&pane) {
                    return None;
                }
                self.set_focused(pane, cx);
                self.show_agent(agent, cx);
                Some(pane)
            }
            DropAction::SplitShow { pane, dir, agent } => self.open_beside(pane, dir, agent, cx),
            DropAction::Swap { pane, with } => {
                let swapped = self.tabs.layout_mut().swap(pane, with);
                swapped.then(|| self.moved(pane, cx))
            }
            DropAction::Move { pane, target, dir } => {
                let moved = self.tabs.layout_mut().move_pane(pane, target, dir);
                moved.then(|| self.moved(pane, cx))
            }
        }
    }

    /// `pane` moved in the layout: it gets the focus, in the split view.
    fn moved(&mut self, pane: PaneId, cx: &mut Context<Self>) -> PaneId {
        self.maximized = None;
        self.tabs.focus(pane);
        self.layout_changed(cx);
        pane
    }
}
