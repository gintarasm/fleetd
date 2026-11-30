//! What [`AppState`] needs from the session: [`SessionApi`], its
//! [`Session`] impl and the stand-in used while there is none.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fleet_proto::PendingSpawn;
use fleet_term::Palette;

use crate::app::pane_view::InputSink;
use crate::app::theme::Theme;
use crate::core::graph_panel::GRAPH_PANEL_PANE;
use crate::core::pane::PaneModel;
use crate::core::peek::PEEK_PANE;
use crate::core::session::RolesReply;
use crate::core::session::{AgentRow, PaneId, Session};
use crate::core::spawn::SpawnRequest;

/// A blocking job reading an agent's output as plain text (see
/// [`SessionApi::read_output`]).
pub type OutputJob = Box<dyn FnOnce() -> Result<String, String> + Send>;

/// A blocking job searching every agent's output (see
/// [`SessionApi::search_output`]).
pub type SearchJob = Box<dyn FnOnce() -> Result<fleet_proto::SearchHits, String> + Send>;

/// A blocking job listing the daemon's workflow actions (see
/// [`SessionApi::list_actions`]).
pub type ActionsJob = Box<dyn FnOnce() -> Result<crate::core::worktree::Actions, String> + Send>;

/// A blocking job listing the daemon's roles (see
/// [`SessionApi::list_roles`]).
pub type RolesJob = Box<dyn FnOnce() -> Result<RolesReply, String> + Send>;

/// A blocking job reading the role an agent was spawned with (see
/// [`SessionApi::agent_role`]).
pub type AgentRoleJob =
    Box<dyn FnOnce() -> Result<Option<fleet_proto::RoleSnapshot>, String> + Send>;

/// A blocking job writing a user role (see [`SessionApi::save_role`]).
pub type SaveRoleJob = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// A blocking request fleetd acks or refuses: a Rename, Edit Labels or
/// Answer sheet waits for it, and shows a refusal (#235).
pub type ReplyJob = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// A blocking job running one workflow action (see
/// [`SessionApi::run_action`]).
pub type ActionJob = Box<dyn FnOnce() -> Result<fleet_proto::ActionResult, String> + Send>;

/// What the workspace needs from the session: [`Session`], or a recording
/// fake in tests.
pub trait SessionApi: InputSink {
    fn agents(&self) -> Vec<AgentRow>;
    /// The agents were listed ([`SessionApi::agents`] holds them).
    fn listed(&self) -> bool {
        false
    }
    /// How many `ListAgents` replies arrived.
    fn lists(&self) -> u64 {
        0
    }
    fn spawn(&self, req: SpawnRequest, cols: u16, rows: u16, pane: PaneId) -> Result<(), String>;
    /// Spawns a role attached to `pane` (ADR 0135).
    fn spawn_role(
        &self,
        _req: fleet_proto::SpawnRole,
        _cols: u16,
        _rows: u16,
        _pane: PaneId,
    ) -> Result<(), String> {
        Err("not connected to a fleetd".into())
    }
    /// A job listing the daemon's roles from `from_dir` (ADR 0135); it
    /// blocks.
    fn list_roles(&self, _from_dir: String) -> RolesJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    /// A job reading an agent's role snapshot; it blocks.
    fn agent_role(&self, _agent_id: u64) -> AgentRoleJob {
        Box::new(|| Ok(None))
    }
    /// A job writing a user role; it blocks.
    fn save_role(&self, _req: fleet_proto::SaveRole) -> SaveRoleJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    fn kill(&self, agent_id: u64);
    /// Restarts an exited agent, unattached (panes follow `AgentRemoved`).
    fn restart(&self, agent_id: u64);
    /// Restarts an exited agent at `cols`x`rows`, attached in `pane`.
    fn restart_in_pane(
        &self,
        pane: PaneId,
        agent_id: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), String>;
    fn forget(&self, ids: Vec<u64>);
    /// A job reading the agent's whole output (fleetd's history, then the
    /// screen) as plain text; it blocks, so it runs off the UI thread.
    fn read_output(&self, _agent_id: u64) -> OutputJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    /// A job searching every agent's output for `query` (ADR 0098); it
    /// blocks, so it runs off the UI thread.
    fn search_output(&self, _query: String, _case_sensitive: bool) -> SearchJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    /// A job listing the daemon's workflow actions (ADR 0094); it blocks.
    fn list_actions(&self) -> ActionsJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    /// A job running a workflow action as the user (ADR 0094); it blocks.
    fn run_action(&self, _call: fleet_proto::RunAction) -> ActionJob {
        Box::new(|| Err("not connected to a fleetd".into()))
    }
    /// Sets an agent's name (ADR 0052).
    fn rename(&self, agent_id: u64, name: String);
    /// Sets, then removes, an agent's labels (Edit Labels, ADR 0087).
    fn set_labels(&self, _agent_id: u64, _set: HashMap<String, String>, _remove: Vec<String>) {}
    /// Types `data` into an agent, shown in a pane or not (Send to
    /// Agents…, ADR 0083).
    fn send_input(&self, _agent_id: u64, _data: Vec<u8>) {}
    /// Answers an agent's open question (ADR 0078).
    fn answer(&self, _agent_id: u64, _question: u64, _text: String) {}
    /// [`SessionApi::rename`] as a job that waits for fleetd's reply
    /// (#235); it blocks.
    fn rename_job(&self, agent_id: u64, name: String) -> ReplyJob {
        self.rename(agent_id, name);
        Box::new(|| Ok(()))
    }
    /// [`SessionApi::set_labels`] as a job that waits for fleetd's reply.
    fn set_labels_job(
        &self,
        agent_id: u64,
        set: HashMap<String, String>,
        remove: Vec<String>,
    ) -> ReplyJob {
        self.set_labels(agent_id, set, remove);
        Box::new(|| Ok(()))
    }
    /// [`SessionApi::answer`] as a job that waits for fleetd's reply.
    fn answer_job(&self, agent_id: u64, question: u64, text: String) -> ReplyJob {
        self.answer(agent_id, question, text);
        Box::new(|| Ok(()))
    }
    /// Forgets every exited or lost agent on the target.
    fn clear_exited(&self);
    /// The graph is shown or hidden: message lines are polled while shown
    /// (ADR 0089).
    fn watch_message_edges(&self, _on: bool) {}
    /// Who wrote to whom lately, oldest first.
    fn message_edges(&self) -> Vec<crate::core::message_lines::Edge> {
        Vec::new()
    }
    /// Restarts fleetd into its binary on disk, agents kept; the outcome
    /// arrives as a `UiEvent`.
    fn restart_daemon(&self) {}
    /// A [`SessionApi::restart_daemon`] is in flight (a further ask is
    /// ignored).
    fn restart_pending(&self) -> bool {
        false
    }
    /// The fleetd binary on disk differs from the running one (stats a
    /// file: not for every frame).
    fn update_available(&self) -> bool {
        false
    }
    /// The latest list's old id to newest successor.
    fn replaced(&self) -> HashMap<u64, u64>;
    /// Agents' spawns waiting for the user's approval (ADR 0079).
    fn pending_spawns(&self) -> Vec<PendingSpawn> {
        Vec::new()
    }
    /// Approves or denies a pending spawn.
    fn decide_spawn(&self, _id: u64, _approve: bool) {}
    fn open_pane(&self, pane: PaneId, agent_id: Option<u64>) -> Arc<Mutex<PaneModel>>;
    /// The peek's read-only connection to `agent_id` (ADR 0103), under
    /// [`PEEK_PANE`]; closed with `close_pane`.
    fn open_peek(&self, agent_id: u64) -> Arc<Mutex<PaneModel>> {
        self.open_pane(PEEK_PANE, Some(agent_id))
    }
    /// The graph's terminal panel's read-only connection to `agent_id`
    /// (ADR 0105), under [`GRAPH_PANEL_PANE`]; closed with `close_pane`.
    fn open_graph_panel(&self, agent_id: u64) -> Arc<Mutex<PaneModel>> {
        self.open_pane(GRAPH_PANEL_PANE, Some(agent_id))
    }
    fn attach(&self, pane: PaneId, agent_id: u64);
    fn close_pane(&self, pane: PaneId);
    fn set_palette(&self, palette: Palette);
    /// Detaches every pane and closes every connection.
    fn shutdown(&self) {}
}

impl SessionApi for Session {
    fn agents(&self) -> Vec<AgentRow> {
        Session::agents(self)
    }

    fn pending_spawns(&self) -> Vec<PendingSpawn> {
        Session::pending_spawns(self)
    }

    fn decide_spawn(&self, id: u64, approve: bool) {
        Session::decide_spawn(self, id, approve);
    }

    fn listed(&self) -> bool {
        Session::listed(self)
    }

    fn lists(&self) -> u64 {
        Session::lists(self)
    }

    fn spawn(&self, req: SpawnRequest, cols: u16, rows: u16, pane: PaneId) -> Result<(), String> {
        Session::spawn(self, req, cols, rows, pane)
    }

    fn spawn_role(
        &self,
        req: fleet_proto::SpawnRole,
        cols: u16,
        rows: u16,
        pane: PaneId,
    ) -> Result<(), String> {
        Session::spawn_role(self, req, cols, rows, pane)
    }

    fn list_roles(&self, from_dir: String) -> RolesJob {
        Box::new(Session::list_roles(self, from_dir))
    }

    fn agent_role(&self, agent_id: u64) -> AgentRoleJob {
        Box::new(Session::agent_role(self, agent_id))
    }

    fn save_role(&self, req: fleet_proto::SaveRole) -> SaveRoleJob {
        Box::new(Session::save_role(self, req))
    }

    fn kill(&self, agent_id: u64) {
        Session::kill(self, agent_id);
    }

    fn restart(&self, agent_id: u64) {
        Session::restart(self, agent_id);
    }

    fn restart_in_pane(
        &self,
        pane: PaneId,
        agent_id: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        Session::restart_in_pane(self, pane, agent_id, cols, rows)
    }

    fn forget(&self, ids: Vec<u64>) {
        Session::forget(self, ids);
    }

    fn read_output(&self, agent_id: u64) -> OutputJob {
        Box::new(Session::read_output(self, agent_id))
    }

    fn search_output(&self, query: String, case_sensitive: bool) -> SearchJob {
        Box::new(Session::search_output(self, query, case_sensitive))
    }

    fn list_actions(&self) -> ActionsJob {
        Box::new(Session::list_actions(self))
    }

    fn run_action(&self, call: fleet_proto::RunAction) -> ActionJob {
        Box::new(Session::run_action(self, call))
    }

    fn rename(&self, agent_id: u64, name: String) {
        Session::rename(self, agent_id, name);
    }

    fn set_labels(&self, agent_id: u64, set: HashMap<String, String>, remove: Vec<String>) {
        Session::set_labels(self, agent_id, set, remove);
    }

    fn answer(&self, agent_id: u64, question: u64, text: String) {
        Session::answer(self, agent_id, question, text);
    }

    fn rename_job(&self, agent_id: u64, name: String) -> ReplyJob {
        let set = HashMap::from([(fleet_client::names::NAME_LABEL.to_owned(), name)]);
        Box::new(Session::set_labels_job(self, agent_id, set, Vec::new()))
    }

    fn set_labels_job(
        &self,
        agent_id: u64,
        set: HashMap<String, String>,
        remove: Vec<String>,
    ) -> ReplyJob {
        Box::new(Session::set_labels_job(self, agent_id, set, remove))
    }

    fn answer_job(&self, agent_id: u64, question: u64, text: String) -> ReplyJob {
        Box::new(Session::answer_job(self, agent_id, question, text))
    }

    fn send_input(&self, agent_id: u64, data: Vec<u8>) {
        Session::send_input(self, agent_id, data);
    }

    fn clear_exited(&self) {
        Session::clear_exited(self);
    }

    fn watch_message_edges(&self, on: bool) {
        Session::watch_message_edges(self, on);
    }

    fn message_edges(&self) -> Vec<crate::core::message_lines::Edge> {
        Session::message_edges(self)
    }

    fn restart_daemon(&self) {
        Session::restart_daemon(self);
    }

    fn restart_pending(&self) -> bool {
        Session::restart_pending(self)
    }

    fn update_available(&self) -> bool {
        Session::update_available(self)
    }

    fn replaced(&self) -> HashMap<u64, u64> {
        Session::replaced(self)
    }

    fn open_pane(&self, pane: PaneId, agent_id: Option<u64>) -> Arc<Mutex<PaneModel>> {
        Session::open_pane(self, pane, agent_id)
    }

    fn open_peek(&self, agent_id: u64) -> Arc<Mutex<PaneModel>> {
        Session::open_peek(self, agent_id)
    }

    fn open_graph_panel(&self, agent_id: u64) -> Arc<Mutex<PaneModel>> {
        Session::open_observer(self, GRAPH_PANEL_PANE, agent_id)
    }

    fn attach(&self, pane: PaneId, agent_id: u64) {
        Session::attach(self, pane, agent_id);
    }

    fn close_pane(&self, pane: PaneId) {
        Session::close_pane(self, pane);
    }

    fn set_palette(&self, palette: Palette) {
        Session::set_palette(self, palette);
    }

    fn shutdown(&self) {
        Session::shutdown(self.clone());
    }
}

/// The session before any fleetd is connected: panes stay empty and
/// nothing reaches a daemon.
pub(super) struct NoSession;

impl InputSink for NoSession {
    fn input(&self, _pane: PaneId, _bytes: Vec<u8>) {}
    fn resize(&self, _pane: PaneId, _cols: u16, _rows: u16) {}
}

impl SessionApi for NoSession {
    fn agents(&self) -> Vec<AgentRow> {
        Vec::new()
    }

    fn spawn(
        &self,
        _req: SpawnRequest,
        _cols: u16,
        _rows: u16,
        _pane: PaneId,
    ) -> Result<(), String> {
        Err("not connected to a fleetd".into())
    }

    fn kill(&self, _agent_id: u64) {}
    fn restart(&self, _agent_id: u64) {}

    fn restart_in_pane(
        &self,
        _pane: PaneId,
        _agent_id: u64,
        _cols: u16,
        _rows: u16,
    ) -> Result<(), String> {
        Err("not connected to a fleetd".into())
    }

    fn forget(&self, _ids: Vec<u64>) {}
    fn rename(&self, _agent_id: u64, _name: String) {}
    fn clear_exited(&self) {}

    fn replaced(&self) -> HashMap<u64, u64> {
        HashMap::new()
    }

    fn open_pane(&self, _pane: PaneId, _agent_id: Option<u64>) -> Arc<Mutex<PaneModel>> {
        Arc::new(Mutex::new(PaneModel::new(Theme::dark().palette)))
    }

    fn attach(&self, _pane: PaneId, _agent_id: u64) {}
    fn close_pane(&self, _pane: PaneId) {}
    fn set_palette(&self, _palette: Palette) {}
}
