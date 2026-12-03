//! Commands on agents: spawn, kill, restart, forget, rename, send,
//! notices, and the reply jobs the sheets wait on.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fleet_client::names::live_names;
use gpui::{App, Context};

use crate::app::new_agent::dir_choices;
use crate::core::broadcast::{RETURN, RETURN_DELAY_MS, SendPlan, encode_text};
use crate::core::drop_paste::{DROP_NEEDS_LOCAL, dropped_text};
use crate::core::layout::Axis;
use crate::core::pane::PaneState;
use crate::core::projects::{self};
use crate::core::question::{ANSWER_GRACE_MS, ShownQuestion, open_question};
use crate::core::session::PaneId;
use crate::core::sidebar::display_name;
use crate::core::sidebar::ended;
use crate::core::sidebar_tree::removable_ended;
use crate::core::spawn::{SpawnRequest, new_terminal, terminal_dir};
use crate::core::target::Target;
use crate::core::titlebar::{UpdateButton, update_button};
use crate::core::toasts::ErrorKind;

use super::{AppState, OutputJob, ReplyJob, SearchJob, lock, real_dir, unix_ms};

impl AppState {
    /// Spawns into the focused pane at its size. The directory becomes a
    /// recent one once the pane shows the new agent.
    pub fn spawn(&mut self, req: SpawnRequest, cx: &mut Context<Self>) -> Result<(), String> {
        let pane = self.tabs.focused();
        self.terminal_in(pane, cx);
        let (cols, rows) = self
            .panes
            .get(&pane)
            .and_then(|v| v.read(cx).grid())
            .unwrap_or((80, 24));
        let cwd = self.expand(&req.cwd);
        let req = SpawnRequest {
            cwd: self.spawn_dir(&cwd),
            ..req
        };
        self.session.spawn(req, cols, rows, pane)?;
        self.pane_sync.spawn_started(pane, cwd);
        self.refresh_chrome(cx);
        cx.notify();
        Ok(())
    }

    /// A spawn from the New agent sheet: as [`AppState::spawn`], and
    /// `command` (as typed, without the prompt) becomes a recent command
    /// once the pane shows the new agent.
    pub fn spawn_from_sheet(
        &mut self,
        req: SpawnRequest,
        command: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.spawn(req, cx)?;
        let command = command.trim().to_owned();
        if !command.is_empty() {
            self.pane_sync.spawn_command(self.tabs.focused(), command);
        }
        Ok(())
    }

    /// New terminal: a login shell (`kind=shell`) in the focused agent's
    /// folder, else the last-used one, else home (a remote daemon's own
    /// directory, as it is unknown here). It opens in a new split when the
    /// focused pane shows an agent and one fits, else in the focused pane,
    /// and that pane is focused.
    pub fn new_terminal(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let focused = self.tabs.focused();
        let focused_agent = self.tabs.agent(focused);
        let cwd = self.start_dir(focused);
        let req = self.terminal_request(cwd);
        if focused_agent.is_some() {
            self.split(Axis::Horizontal, cx);
        }
        self.spawn(req, cx)
    }

    /// New terminal's request: a login shell in `cwd`.
    pub(in crate::app) fn terminal_request(&self, cwd: String) -> SpawnRequest {
        let shell = std::env::var("SHELL").ok();
        let infos: Vec<_> = self.agents.iter().map(|r| r.info.clone()).collect();
        new_terminal(&self.target, shell.as_deref(), cwd, &live_names(&infos))
    }

    /// Where something started next to `pane` runs: its agent's folder,
    /// else the last-used one, else home (a remote daemon's own directory,
    /// as it is unknown here).
    pub(in crate::app) fn start_dir(&self, pane: PaneId) -> String {
        let cwd = self
            .tabs
            .agent(pane)
            .and_then(|id| self.agents.iter().find(|r| r.info.id == id))
            .map(|r| r.info.cwd.as_str());
        let recent = self
            .gui_state
            .recent_dirs
            .get(&self.target.to_string())
            .cloned()
            .unwrap_or_default();
        // In a project its default folder comes before the recent ones.
        let recent = projects::dirs_for(self.current_project(), recent);
        let home = match self.target {
            Target::Local => self.home.to_string_lossy().into_owned(),
            Target::Ssh { .. } => String::new(),
        };
        terminal_dir(cwd, &recent, &home)
    }

    /// `pane` shows an agent, or a spawn is on its way into it.
    pub(in crate::app) fn pane_filled(&self, pane: PaneId) -> bool {
        self.tabs.agent(pane).is_some() || self.pane_sync.is_starting(pane)
    }

    /// The agents some pane of the shown tab shows.
    pub(in crate::app) fn on_screen(&self) -> HashSet<u64> {
        let layout = self.tabs.layout();
        layout
            .panes()
            .into_iter()
            .filter_map(|p| layout.agent(p))
            .collect()
    }

    /// A spawn's folder as sent: on this Mac its real path (so the new
    /// agent's cwd matches the projects' stored folders); a remote one as
    /// typed.
    pub(in crate::app) fn spawn_dir(&self, dir: &str) -> String {
        match self.target {
            Target::Local => real_dir(dir),
            Target::Ssh { .. } => dir.to_owned(),
        }
    }

    /// `~` is the home directory for a local daemon; remote paths are the
    /// remote host's, passed as typed.
    pub(super) fn expand(&self, dir: &str) -> String {
        if self.target != Target::Local {
            return dir.to_owned();
        }
        match dir.strip_prefix('~') {
            Some("") => self.home.to_string_lossy().into_owned(),
            Some(rest) if rest.starts_with('/') => {
                format!("{}{rest}", self.home.to_string_lossy())
            }
            _ => dir.to_owned(),
        }
    }

    pub fn kill(&self, agent_id: u64) {
        self.session.kill(agent_id);
    }

    /// Approves or denies an agent's pending spawn (ADR 0079).
    pub fn decide_spawn(&self, id: u64, approve: bool) {
        self.session.decide_spawn(id, approve);
    }

    /// Restarts an exited agent from the sidebar: panes showing it follow.
    pub fn restart(&mut self, agent_id: u64) {
        self.session.restart(agent_id);
    }

    pub fn forget(&self, agent_id: u64) {
        self.session.forget(vec![agent_id]);
    }

    /// Remove subtree (graph): one `ForgetAgents` with every id.
    pub fn forget_many(&self, ids: Vec<u64>) {
        if !ids.is_empty() {
            self.session.forget(ids);
        }
    }

    pub fn rename(&self, agent_id: u64, name: String) {
        self.session.rename(agent_id, name);
    }

    pub fn set_labels(&self, agent_id: u64, set: HashMap<String, String>, remove: Vec<String>) {
        self.session.set_labels(agent_id, set, remove);
    }

    /// Answers `agent_id`'s open question (ADR 0078), unless an answer to
    /// it is already on its way (ADR 0190): false then, and nothing is
    /// sent. Until fleetd closes the question the row, the pane and the
    /// card show what was sent instead of the choices.
    pub fn answer(
        &mut self,
        agent_id: u64,
        question: u64,
        text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mark_answered(agent_id, question, &text, cx).is_none() {
            return false;
        }
        self.session.answer(agent_id, question, text);
        true
    }

    /// Records an answer as on its way (a choice, or the Answer sheet's
    /// send): when it was sent, for [`AppState::answer_failed`]; `None` if
    /// one already is.
    pub fn mark_answered(
        &mut self,
        agent_id: u64,
        question: u64,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Option<i64> {
        let at = unix_ms();
        if !self.answered.mark(agent_id, question, text, at) {
            return None;
        }
        self.refresh_chrome(cx);
        cx.notify();
        // Still open after the grace (the answer was lost): the choices
        // come back.
        let grace = Duration::from_millis(ANSWER_GRACE_MS.unsigned_abs());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(grace).await;
            let _ = this.update(cx, |a, cx| {
                a.refresh_chrome(cx);
                cx.notify();
            });
        })
        .detach();
        Some(at)
    }

    /// The answer sent at `at` was refused: its question takes answers
    /// again.
    pub fn answer_failed(&mut self, agent_id: u64, question: u64, at: i64, cx: &mut Context<Self>) {
        self.answered.forget(agent_id, question, at);
        self.refresh_chrome(cx);
        cx.notify();
    }

    /// What was sent to `question` of `agent_id`, while it is on its way.
    pub fn answer_sent(&self, agent_id: u64, question: u64) -> Option<&Arc<str>> {
        self.answered
            .pending(agent_id, question, unix_ms())
            .map(|s| &s.text)
    }

    /// `agent_id`'s open question, shown (ADR 0190).
    pub fn question_of(&self, agent_id: u64) -> Option<&Arc<ShownQuestion>> {
        self.questions.get(&agent_id)
    }

    pub fn questions(&self) -> &HashMap<u64, Arc<ShownQuestion>> {
        &self.questions
    }

    /// The answers on their way (ADR 0190).
    pub fn answered(&self) -> &crate::core::question::Answered {
        &self.answered
    }

    /// Rebuilds [`AppState::question_of`] from the list, keeping a
    /// question that did not change; drops answers whose question closed.
    pub(super) fn refresh_questions(&mut self) {
        let mut old = std::mem::take(&mut self.questions);
        self.questions = self
            .agents
            .iter()
            .filter_map(|r| {
                let q = open_question(&r.info)?;
                let kept = old
                    .remove(&r.info.id)
                    .filter(|s| s.id == q.id && *s.text == *q.text);
                Some((
                    r.info.id,
                    kept.unwrap_or_else(|| Arc::new(ShownQuestion::new(&q))),
                ))
            })
            .collect();
        let questions = &self.questions;
        self.answered
            .retain_open(|agent| questions.get(&agent).map(|q| q.id));
    }

    /// A job reading `agent_id`'s output as plain text (ADR 0086).
    pub(in crate::app) fn read_output(&self, agent_id: u64) -> OutputJob {
        self.session.read_output(agent_id)
    }

    /// A job searching every agent's output (ADR 0098).
    pub(in crate::app) fn search_output(&self, query: String, case_sensitive: bool) -> SearchJob {
        self.session.search_output(query, case_sensitive)
    }

    /// Forgets these agents (fleetd refuses running ones).
    pub(in crate::app) fn forget_all(&self, ids: Vec<u64>) {
        if !ids.is_empty() {
            self.session.forget(ids);
        }
    }

    /// An agent's OSC 52 copy (ADR 0168): onto the clipboard with a notice
    /// naming the agent, so none changes it unseen; dropped when
    /// `[gui] agent_clipboard` is off.
    pub(super) fn agent_copied(
        &mut self,
        agent: Option<u64>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if !self.config.agent_clipboard {
            return;
        }
        let name = agent.map_or_else(
            || "An agent".to_owned(),
            |id| {
                self.agents
                    .iter()
                    .find(|r| r.info.id == id)
                    .map_or_else(|| format!("Agent {id}"), |r| display_name(&r.info))
            },
        );
        let chars = text.chars().count();
        let unit = if chars == 1 {
            "character"
        } else {
            "characters"
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.show_notice(format!("{name} copied {chars} {unit} to the clipboard"), cx);
    }

    /// Shows `text` in the neutral toast, which closes on its own after
    /// [`crate::core::toasts::NOTICE_TTL`] (or on its ✕); errors are not touched.
    pub fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.set_notice(text, false, cx);
    }

    /// [`AppState::show_notice`] with a "Show in Settings" that opens
    /// Settings › Roles (a role was saved).
    pub fn show_roles_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.set_notice(text, true, cx);
    }

    fn set_notice(&mut self, text: String, shows_roles: bool, cx: &mut Context<Self>) {
        self.toasts.show_notice(text, shows_roles, Instant::now());
        self.schedule_notice_expiry(cx);
        cx.notify();
    }

    /// Wakes once, when the notice is due to close.
    fn schedule_notice_expiry(&mut self, cx: &mut Context<Self>) {
        self.notice_expiry = self.toasts.notice_expiry().map(|at| {
            cx.spawn(async move |this, cx| {
                let wait = at.saturating_duration_since(Instant::now());
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |s, cx| {
                    // The timer waited until `at`: prune as of then at least.
                    if s.toasts.prune(Instant::now().max(at)) {
                        cx.notify();
                    }
                    s.notice_expiry = None;
                });
            })
        });
    }

    /// Types `data` into an agent (Send to Agents…, ADR 0083).
    pub fn send_input(&self, agent_id: u64, data: Vec<u8>) {
        self.session.send_input(agent_id, data);
    }

    /// Send to Agents… (ADR 0083): types the plan's text into each
    /// target, as `fleet send` does (a bracketed paste for several lines
    /// where a pane says the agent wants one), then the Return,
    /// [`RETURN_DELAY_MS`] later if there was text.
    pub fn send_text(&mut self, plan: &SendPlan, cx: &mut Context<Self>) {
        if !plan.text.is_empty() {
            for &id in &plan.targets {
                let bracketed = self.bracketed_paste(id, cx).unwrap_or(false);
                self.send_input(id, encode_text(&plan.text, bracketed));
            }
        }
        if !plan.press_return {
            return;
        }
        let targets = plan.targets.clone();
        if !plan.return_delayed() {
            for id in targets {
                self.send_input(id, RETURN.to_vec());
            }
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(RETURN_DELAY_MS))
                .await;
            let _ = this.update(cx, |a, _| {
                for id in targets {
                    a.send_input(id, RETURN.to_vec());
                }
            });
        })
        .detach();
    }

    /// Whether a pane showing `agent_id` (in any tab) has bracketed paste
    /// on; `None` when no pane shows it.
    pub fn bracketed_paste(&self, agent_id: u64, cx: &App) -> Option<bool> {
        self.panes
            .iter()
            .filter(|(pane, _)| self.pane_agent(**pane) == Some(agent_id))
            .map(|(_, view)| view.read(cx).bracketed_paste())
            .reduce(|a, b| a || b)
    }

    /// The summary bar's Remove: forgets the agent `pane` shows if it
    /// exited or is lost; otherwise does nothing. The pane empties when the
    /// node announces the removal.
    pub fn remove_in_pane(&self, pane: PaneId, cx: &App) {
        if let Some(agent) = self.ended_agent(pane, cx) {
            self.forget(agent);
        }
    }

    /// The agent `pane` shows, if it exited or is lost.
    fn ended_agent(&self, pane: PaneId, cx: &App) -> Option<u64> {
        let view = self.panes.get(&pane)?;
        let (state, shown) = {
            let m = lock(view.read(cx).model_handle());
            (m.state(), m.agent_id())
        };
        match state {
            // The final screen on show is that agent's.
            PaneState::Exited(_) => shown,
            // The attach failed: the agent is the one the layout names.
            PaneState::Lost => self.tabs.agent(pane).or(shown),
            _ => None,
        }
    }

    /// Clear exited. Every ended agent goes in one request fleetd answers
    /// under its lock (ADR 0070), unless an ended agent has a running
    /// descendant: that one stays (ADR 0074), so the ones that may go are
    /// named.
    pub fn clear_exited(&self) {
        let removable = removable_ended(&self.agents);
        let ended = self.agents.iter().filter(|r| ended(r)).count();
        if removable.len() == ended {
            self.session.clear_exited();
        } else if !removable.is_empty() {
            self.session.forget(removable);
        }
    }

    /// Restarts fleetd into its binary on disk; agents keep running and
    /// the outcome is shown as a toast. Asked again while one is in flight
    /// (a double click), it does nothing.
    pub fn restart_daemon(&mut self, cx: &mut Context<Self>) {
        if self.updating {
            return;
        }
        self.session.restart_daemon();
        self.updating = self.session.restart_pending();
        cx.notify();
    }

    /// The bar's Update fleetd button, if it shows.
    pub fn update_button(&self) -> Option<UpdateButton> {
        update_button(self.update_available, self.updating)
    }

    /// Re-checks whether a newer fleetd is on disk. Stats a file, so it runs
    /// on connect and when the window gains focus, never per frame.
    pub fn refresh_update_available(&mut self, cx: &mut Context<Self>) {
        let available = self.session.update_available();
        if available != self.update_available {
            self.update_available = available;
            cx.notify();
        }
    }

    /// Files dropped from Finder on `agent`'s sidebar row: their quoted
    /// paths are typed into it (ADR 0081), through a pane of the shown
    /// tab showing it (the focused one first: bracketed paste as it
    /// asked), else on the control connection, unbracketed
    /// (as Send to Agents…, so a refusal shows an error). Not for an
    /// ended agent; on a remote target, a notice instead.
    pub fn drop_paths_on_agent(&mut self, agent: u64, paths: &[String], cx: &mut Context<Self>) {
        if self.target != Target::Local {
            self.show_notice(DROP_NEEDS_LOCAL.to_owned(), cx);
            return;
        }
        let running = self.agents.iter().any(|r| r.info.id == agent && !ended(r));
        let Some(text) = dropped_text(paths).filter(|_| running) else {
            return;
        };
        let focused = self.tabs.focused();
        let pane = self
            .tabs
            .layout()
            .panes()
            .into_iter()
            .filter(|p| self.tabs.agent(*p) == Some(agent))
            .min_by_key(|p| *p != focused);
        match pane.and_then(|p| self.panes.get(&p)) {
            Some(view) => view.update(cx, |v, cx| v.paste_text(&text, cx)),
            None => self.session.send_input(agent, text.into_bytes()),
        }
    }

    /// Adds `text` to the top of the error toast's queue, until
    /// dismissed; a notice showing stays.
    pub(in crate::app) fn show_error(&mut self, text: String, cx: &mut Context<Self>) {
        eprintln!("fleet-gui: {text}");
        self.toasts.push_error(text, ErrorKind::Plain);
        cx.notify();
    }

    /// Exited or lost agents Clear exited removes: not an ended parent
    /// while one of its descendants runs (ADR 0074).
    pub fn ended_count(&self) -> usize {
        removable_ended(&self.agents).len()
    }

    /// The ids of the exited or lost agents Clear exited removes: not an
    /// ended parent while one of its descendants runs (ADR 0074).
    pub fn ended_ids(&self) -> Vec<u64> {
        removable_ended(&self.agents)
    }

    /// Restarts the agent the focused pane shows, in that pane at its
    /// size, if it exited or is lost; otherwise does nothing.
    pub fn restart_focused(&mut self, cx: &mut Context<Self>) {
        let pane = self.tabs.focused();
        let Some(agent) = self.ended_agent(pane, cx) else {
            return;
        };
        let Some(view) = self.panes.get(&pane) else {
            return;
        };
        let (cols, rows) = view.read(cx).grid().unwrap_or((80, 24));
        match self.session.restart_in_pane(pane, agent, cols, rows) {
            Ok(()) => {
                self.pane_sync.restart_started(pane, agent);
            }
            Err(e) => {
                self.toasts.push_error(e, ErrorKind::Plain);
                cx.notify();
            }
        }
    }

    /// The New agent sheet's directories.
    pub fn dir_choices(&self) -> Vec<String> {
        let recent = self
            .gui_state
            .recent_dirs
            .get(&self.target.to_string())
            .map_or(&[][..], Vec::as_slice);
        projects::dirs_for(self.current_project(), dir_choices(recent, &self.agents))
    }

    /// The New agent sheet's recent commands for the target, most recent
    /// first.
    pub fn recent_commands(&self) -> Vec<String> {
        self.gui_state
            .recent_commands
            .get(&self.target.to_string())
            .cloned()
            .unwrap_or_default()
    }

    /// A job renaming an agent that waits for fleetd's reply (Rename).
    pub fn rename_job(&self, agent_id: u64, name: String) -> ReplyJob {
        self.session.rename_job(agent_id, name)
    }

    /// A job editing an agent's labels that waits for fleetd's reply
    /// (Edit Labels).
    pub fn labels_job(
        &self,
        agent_id: u64,
        set: HashMap<String, String>,
        remove: Vec<String>,
    ) -> ReplyJob {
        self.session.set_labels_job(agent_id, set, remove)
    }

    /// A job answering an agent's open question that waits for fleetd's
    /// reply (the Answer sheet).
    pub fn answer_job(&self, agent_id: u64, question: u64, text: String) -> ReplyJob {
        self.session.answer_job(agent_id, question, text)
    }

    /// The live agents' names, which a generated name avoids.
    pub(in crate::app) fn live_names(&self) -> Vec<String> {
        let infos: Vec<_> = self.agents.iter().map(|r| r.info.clone()).collect();
        live_names(&infos).into_iter().map(str::to_owned).collect()
    }
}
