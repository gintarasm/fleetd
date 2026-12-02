//! Finished agents (issue #317, ADR 0193): what folds into the sidebar's
//! Finished lists, dismissing a badged finish, quiet exits and closing
//! the panes of cleanly finished agents.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use gpui::Context;

use crate::core::finished::{Finish, finish_of};
use crate::core::sidebar::Finishing;

use super::AppState;

/// How long a cleanly finished agent's panes stay before they close.
pub const CLOSE_GRACE: Duration = Duration::from_secs(5);

impl AppState {
    /// What folds into the sidebar's Finished lists now, for the current
    /// target.
    pub fn finishing(&self, now_ms: i64) -> Finishing<'_> {
        static NONE_IDS: BTreeSet<u64> = BTreeSet::new();
        static NONE_TITLES: BTreeSet<String> = BTreeSet::new();
        let key = self.target_key();
        Finishing {
            prefs: self.config.finished_prefs(),
            dismissed: self
                .gui_state
                .dismissed_finished
                .get(&key)
                .unwrap_or(&NONE_IDS),
            open: self
                .gui_state
                .finished_open
                .get(&key)
                .unwrap_or(&NONE_TITLES),
            now_ms,
            all: self.shown_agents(),
        }
    }

    /// How agent `id` finished; `None` while it runs or if not listed.
    pub fn finish(&self, id: u64) -> Option<Finish> {
        self.agents
            .iter()
            .find(|r| r.info.id == id)
            .and_then(finish_of)
    }

    /// Dismisses a failed or unreported finish: its row folds like a
    /// clean one, remembered per target. Agents no longer listed leave
    /// the saved set.
    pub fn dismiss_finished(&mut self, id: u64, cx: &mut Context<Self>) {
        let key = self.target_key();
        let agents = &self.agents;
        let set = self.gui_state.dismissed_finished.entry(key).or_default();
        set.insert(id);
        set.retain(|id| agents.iter().any(|r| r.info.id == *id));
        self.schedule_save(cx);
        cx.notify();
    }

    /// Opens or closes the Finished list of sidebar group `title`,
    /// remembered per target.
    pub fn toggle_finished(&mut self, title: &str, cx: &mut Context<Self>) {
        let key = self.target_key();
        let set = self.gui_state.finished_open.entry(key.clone()).or_default();
        if !set.remove(title) {
            set.insert(title.to_owned());
        }
        if set.is_empty() {
            self.gui_state.finished_open.remove(&key);
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// Agents that just ended: those that finished cleanly have their
    /// panes closed after [`CLOSE_GRACE`], when `[gui]
    /// close_finished_panes` is on.
    pub(super) fn close_finished_later(&mut self, ended: &[u64], cx: &mut Context<Self>) {
        if !self.config.close_finished_panes {
            return;
        }
        let at = Instant::now() + CLOSE_GRACE;
        let clean: Vec<u64> = ended
            .iter()
            .copied()
            .filter(|&id| self.finish(id) == Some(Finish::Clean))
            .collect();
        if clean.is_empty() {
            return;
        }
        self.finished_to_close
            .extend(clean.into_iter().map(|id| (id, at)));
        self.schedule_finished_close(cx);
    }

    fn schedule_finished_close(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.finished_to_close.iter().map(|(_, at)| *at).min() else {
            self.finished_close = None;
            return;
        };
        self.finished_close = Some(cx.spawn(async move |this, cx| {
            let wait = at.saturating_duration_since(Instant::now());
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |s, cx| s.close_due_finished(Instant::now().max(at), cx));
        }));
    }

    /// Closes the panes of the agents due by `now`, except the shown
    /// tab's focused pane (the user is looking at it), and only while the
    /// agent is still finished cleanly (a restart keeps its panes). ⌘⇧T
    /// reopens them.
    pub(super) fn close_due_finished(&mut self, now: Instant, cx: &mut Context<Self>) {
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.finished_to_close)
            .into_iter()
            .partition(|(_, at)| *at <= now);
        self.finished_to_close = later;
        let focused = self.tabs.focused();
        let mut changed = false;
        for (id, _) in due {
            if !self.config.close_finished_panes || self.finish(id) != Some(Finish::Clean) {
                continue;
            }
            let panes: Vec<_> = self
                .tabs
                .panes()
                .into_iter()
                .filter(|&p| p != focused && self.tabs.agent(p) == Some(id))
                .collect();
            for pane in panes {
                changed |= self.close_pane_of_finished(pane, id, cx);
            }
        }
        self.schedule_finished_close(cx);
        if changed {
            self.layout_changed(cx);
        }
    }
}
