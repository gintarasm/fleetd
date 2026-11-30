//! What outlives the window (the app is resident): the session, the
//! layout, the panes and the saved state. [`AppState`] is a gpui global
//! entity; the [`Workspace`](super::workspace::Workspace) window draws it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fleet_client::names::{live_names, name_of};
use fleet_client::projects::Project;
use fleet_proto::PendingSpawn;
use fleet_term::Palette;
use gpui::{App, AppContext, Context, Entity, Global, Task, WindowHandle, px};

use super::diff_pane::DiffPane;
use super::new_agent::dir_choices;
use super::pane_view::{InputSink, PaneChrome, PaneView};
use super::sidebar_view::{TabMark, TabMarks, program_name};
use super::theme::Theme;
use super::workspace::Workspace;
use crate::core::broadcast::{RETURN, RETURN_DELAY_MS, SendPlan, encode_text};
use crate::core::config::{GuiConfig, load_config, remove_gui_keys};
use crate::core::drag_drop::DropAction;
use crate::core::drop_paste::{DROP_NEEDS_LOCAL, dropped_text};
use crate::core::ended::run_time;
use crate::core::feedback::{self, ExitNote, ExitToasts};
use crate::core::git;
use crate::core::graph_panel::GRAPH_PANEL_PANE;
use crate::core::layout::MAX_PANES;
use crate::core::layout::{Axis, Dir, Layout, SplitId};
use crate::core::needs_you::{Since, next_after};
use crate::core::new_children::NewChildren;
use crate::core::pane::{PaneModel, PaneState};
use crate::core::pane_sync::{Action, PaneSnap, PaneSync, changes_layout};
use crate::core::peek::PEEK_PANE;
use crate::core::projects::{self, Badge, Membership, Parked, View};
use crate::core::question::open_question;
use crate::core::roles::{Preset, Roles, detect_presets, usable};
use crate::core::row_preview::only_activity_changed;
use crate::core::session::RolesReply;
use crate::core::session::{AgentRow, ConnState, PaneId, Session, UiEvent, restart_failure_text};
use crate::core::settings::{Change, default_change, save_changes};
use crate::core::shortcuts::ClosedPanes;
use crate::core::sidebar::display_name;
use crate::core::sidebar::{GroupBy, ended, tilde, toggle_collapsed};
use crate::core::sidebar_tree::{removable_ended, toggle_disclosure};
use crate::core::spawn::{SpawnRequest, new_terminal, terminal_dir};
use crate::core::state::{
    GuiState, MAX_RECENT_COMMANDS, MAX_RECENT_DIRS, MAX_RECENT_TARGETS, push_recent,
};
use crate::core::status::{
    AgentStatus, Alerts, DotFill, NotifyAuth, alert_text, dot_fill, live_report,
    notify_auth_notice, statuses, withdrawals,
};
use crate::core::style::chrome;
use crate::core::tabs::Tabs;
use crate::core::target::Target;
use crate::core::titlebar::{UpdateButton, update_button};
use crate::core::toasts::{ErrorKind, Toasts, Top};
use crate::core::worktree::{Actions, can_show_changes, refresh_on};
use crate::core::zoom::{FontZoom, Zoom};

/// At most this many folders' role lists are kept.
const MAX_ROLE_LISTS: usize = 32;

/// The roles as listed from one folder (ADR 0135).
#[derive(Clone, Debug)]
pub struct ListedRoles {
    pub roles: Arc<Roles>,
    /// [`AppState::roles_seq`] when it arrived.
    pub seq: u64,
}

/// How long a user's spawn whose folder is in no project waits for its
/// git facts before it is left unstamped (ADR 0143).
pub const STAMP_WAIT: Duration = Duration::from_secs(5);

/// Saved state is written once it has been still this long.
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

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
struct NoSession;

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

/// Applies the session's events from `ui`, in batches.
fn follow(ui: async_channel::Receiver<UiEvent>, cx: &mut Context<AppState>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while let Ok(first) = ui.recv().await {
            let batch: Vec<UiEvent> = std::iter::once(first)
                .chain(std::iter::from_fn(|| ui.try_recv().ok()))
                .collect();
            if this.update(cx, |s, cx| s.apply_events(batch, cx)).is_err() {
                break;
            }
        }
    })
}

fn lock(m: &Mutex<PaneModel>) -> MutexGuard<'_, PaneModel> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The view saved as shown on `target`, and its tabs, their new panes
/// numbered above every saved view's (pane ids stay unique across
/// projects).
fn view_tabs(state: &GuiState, target: &Target) -> (View, Tabs) {
    let project = state.current_project(target).map(str::to_owned);
    let floor = state.pane_floor(target);
    let mut tabs = state
        .saved_project_tabs(target, project.as_deref())
        .unwrap_or_else(|| Tabs::single_at(PaneId(floor)));
    tabs.reserve_ids(floor);
    (project, tabs)
}

/// `dir` as a local process will run in it: its real path when it exists
/// (projects' folders are stored as real paths, ADR 0140), else as given.
fn real_dir(dir: &str) -> String {
    if dir.is_empty() {
        return String::new();
    }
    std::fs::canonicalize(dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| dir.to_owned())
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// The process-wide [`AppState`].
struct AppGlobal(Entity<AppState>);

impl Global for AppGlobal {}

/// Everything that outlives the window: closing it keeps the session and
/// every pane attached.
pub struct AppState {
    session: Arc<dyn SessionApi>,
    /// A fleetd is connected (false before the first connect).
    live: bool,
    /// Bumped by every [`AppState::replace_session`]: pane ids from before
    /// a switch name nothing.
    session_epoch: u64,
    pub(super) target: Target,
    state_dir: PathBuf,
    pub(super) home: PathBuf,
    pub(super) config: GuiConfig,
    /// ⌘+ / ⌘− / ⌘0 (window-wide, not saved).
    zoom: FontZoom,
    gui_state: GuiState,
    /// Which parents' children the user opened (true) or closed in the
    /// sidebar this session; the default is by child count (ADR 0074).
    disclosure: HashMap<u64, bool>,
    /// The workspace tabs, each a layout with its focused pane (ADR 0061).
    /// Every tab's panes are open; only the shown tab's are drawn.
    tabs: Tabs,
    panes: HashMap<PaneId, Entity<PaneView>>,
    /// The peek (ADR 0103), while open: its agent and its view, on a
    /// read-only connection outside the layout.
    peek: Option<(u64, Entity<PaneView>)>,
    /// The graph's terminal panel (ADR 0105), while open: its agent and
    /// its view, on a read-only connection outside the layout.
    graph_panel: Option<(u64, Entity<PaneView>)>,
    /// The agents of panes closed lately, for ⌘⇧T (not saved).
    closed: ClosedPanes,
    /// The shown tab's pane filling the pane area, if any (not saved).
    pub(super) maximized: Option<PaneId>,
    /// OSC titles of the agents shown in panes.
    pub(super) titles: HashMap<u64, String>,
    pub(super) theme: Theme,
    pub(super) agents: Vec<AgentRow>,
    /// Who wrote to whom lately: the graph's message lines (ADR 0089).
    pub(super) message_edges: Vec<crate::core::message_lines::Edge>,
    /// Each non-shell agent's status (ADR 0042), as of the last
    /// [`AppState::refresh_status`].
    pub(super) statuses: HashMap<u64, AgentStatus>,
    /// Agents whose pane rang the bell where you were not looking; cleared
    /// once a pane showing it is focused in the active window.
    pub(super) bells: HashSet<u64>,
    /// Agents' spawns waiting for the user's approval (ADR 0079).
    pub(super) pending_spawns: Vec<PendingSpawn>,
    /// Children spawned while the GUI watched, highlighted briefly.
    pub(super) new_children: NewChildren,
    alerts: Alerts,
    /// What macOS last answered when asked to let fleetd notify, while
    /// notifications are on (#243); `None` until it answers.
    notify_auth: Option<NotifyAuth>,
    /// How that is asked ([`super::attention::authorize`]; a fake in tests).
    authorizer: super::attention::Authorizer,
    /// Since when each agent has had its status: what "next agent that
    /// needs you" orders by (ADR 0100).
    since: Since,
    /// The window is open and has focus: no notifications then.
    window_active: bool,
    /// The error queue (kept until dismissed) and the neutral notice
    /// (gone after a few seconds), ADR 0171.
    pub(super) toasts: Toasts,
    /// Closes the notice when its time is up (one timer, no ticking).
    notice_expiry: Option<Task<()>>,
    /// Agents that exited while the window watched (#44), each with a
    /// Restart; they go on their own after a while.
    pub(super) exit_toasts: ExitToasts,
    /// Removes the oldest exit toast when its time is up (no ticking).
    exit_expiry: Option<Task<()>>,
    /// The agent whose success is being celebrated, and since when.
    pub(super) celebrating: Option<(u64, Instant)>,
    /// A config error from launch, still shown after the first connect.
    config_error: Option<String>,
    /// What is on its way into each pane, and which layout agents the
    /// latest lists left out.
    pane_sync: PaneSync,
    /// The presets found on `PATH` for this target, once asked for
    /// (`[gui] presets` unset; ADR 0084).
    detected_presets: Option<(Target, Vec<Preset>)>,
    /// The daemon's roles as last listed for this session, by the folder
    /// they were listed from (ADR 0135: project roles are that folder's
    /// checkout's): fetched when the sheet, the split chooser, the palette
    /// or Settings opens, never at launch.
    roles: HashMap<String, ListedRoles>,
    /// [`AppState::role_chips`].
    role_chips: HashMap<u64, gpui::SharedString>,
    /// Lists that arrived this session.
    roles_seq: u64,
    /// Bumped when a list arrives: views showing roles follow.
    roles_generation: u64,
    /// Requests asked so far, and each folder's latest (an older reply
    /// is dropped).
    roles_asks: u64,
    roles_asked: HashMap<String, u64>,
    /// When the control connection retries, while it is down.
    reconnect_at: Option<Instant>,
    /// A newer fleetd binary is on disk (see [`AppState::refresh_update_available`]).
    pub(super) update_available: bool,
    /// The restart [`AppState::restart_daemon`] asked for is in flight.
    updating: bool,
    pub(super) window: Option<WindowHandle<Workspace>>,
    /// Saved state not yet written.
    dirty: bool,
    /// The last save failed: its error was shown, and is not shown again
    /// until a save works.
    save_failing: bool,
    save_task: Option<Task<()>>,
    /// Diff panes (ADR 0094): layout leaves with no terminal behind them.
    diff_panes: HashMap<PaneId, Entity<DiffPane>>,
    /// The daemon's workflow actions (ADR 0094), asked once per connect.
    actions: Actions,
    /// The project shown (`None`: All; projects spec §4). `tabs` are its.
    project: View,
    /// The other views' tabs opened this session, their panes attached.
    parked: Parked,
    /// The daemon's projects as last listed (`projects.ls`), fetched after
    /// the first frame, never at launch.
    projects: Vec<Project>,
    /// `projects.ls` answered this session.
    projects_listed: bool,
    /// Bumped by every `projects.ls` asked: only the latest one's answer
    /// is taken (an older one arriving late would undo a newer list).
    projects_gen: u64,
    /// Why the last `projects.ls` failed (Settings › Projects says so).
    projects_error: Option<String>,
    /// Which project each agent is in: computed when the agent list or
    /// the project list changes, never per frame.
    membership: Membership,
    /// The shown project's rows (All shows `agents` itself).
    project_rows: Vec<AgentRow>,
    /// Per project, its ended agents when last shown.
    seen_ended: HashMap<String, HashSet<u64>>,
    /// Each project's badge.
    badges: BTreeMap<String, Badge>,
    /// The titlebar picker's title and badge, kept so a frame copies no
    /// strings.
    project_chip: (gpui::SharedString, Option<gpui::SharedString>),
    /// The window drew its first frame.
    painted: bool,
    /// The user's spawns not yet stamped `project=` (ADR 0140), with when
    /// they were asked for.
    to_stamp: HashMap<u64, Instant>,
    /// Agents the user restarted: their successors are stamped too.
    restarted: HashSet<u64>,
    _events: Task<()>,
}

impl AppState {
    /// Restores the target's saved layout, opening (and attaching) its
    /// panes, and follows the session's events from `ui`.
    pub fn new(
        session: Arc<dyn SessionApi>,
        ui: async_channel::Receiver<UiEvent>,
        target: Target,
        state_dir: PathBuf,
        config: GuiConfig,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        // A bad state file is moved aside and shown in the error toast:
        // launched from the Dock, stderr is unseen (issue #241).
        let (gui_state, state_error) = GuiState::load_reporting(&state_dir);
        let (project, tabs) = view_tabs(&gui_state, &target);
        session.set_palette(theme.palette);
        cx.set_global(theme);
        let events = follow(ui, cx);
        let mut s = AppState {
            agents: session.agents(),
            message_edges: Vec::new(),
            session,
            live: true,
            session_epoch: 0,
            target,
            state_dir,
            home: home_dir(),
            config,
            gui_state,
            tabs,
            panes: HashMap::new(),
            peek: None,
            graph_panel: None,
            zoom: FontZoom::default(),
            disclosure: HashMap::new(),
            closed: ClosedPanes::default(),
            maximized: None,
            titles: HashMap::new(),
            theme,
            statuses: HashMap::new(),
            bells: HashSet::new(),
            pending_spawns: Vec::new(),
            new_children: NewChildren::default(),
            alerts: Alerts::default(),
            notify_auth: None,
            authorizer: std::rc::Rc::new(super::attention::authorize),
            since: Since::default(),
            window_active: false,
            toasts: {
                let mut t = Toasts::default();
                if let Some(e) = state_error {
                    t.push_error(e, ErrorKind::Plain);
                }
                t
            },
            notice_expiry: None,
            config_error: None,
            exit_toasts: ExitToasts::default(),
            exit_expiry: None,
            celebrating: None,
            pane_sync: PaneSync::default(),
            detected_presets: None,
            roles: HashMap::new(),
            role_chips: HashMap::new(),
            roles_seq: 0,
            roles_generation: 0,
            roles_asks: 0,
            roles_asked: HashMap::new(),
            reconnect_at: None,
            update_available: false,
            updating: false,
            window: None,
            dirty: false,
            save_failing: false,
            save_task: None,
            diff_panes: HashMap::new(),
            actions: Actions::Unknown,
            project,
            parked: Parked::default(),
            projects: Vec::new(),
            projects_listed: false,
            projects_gen: 0,
            projects_error: None,
            membership: Membership::default(),
            project_rows: Vec::new(),
            seen_ended: HashMap::new(),
            badges: BTreeMap::new(),
            project_chip: ("All".into(), None),
            painted: false,
            to_stamp: HashMap::new(),
            restarted: HashSet::new(),
            _events: events,
        };
        s.refresh_role_chips();
        s.refresh_membership();
        for pane in s.tabs.panes() {
            let agent = s.tabs.agent(pane);
            s.open(pane, agent, cx);
        }
        s.refresh_chrome(cx);
        if s.config.notifications {
            s.ask_to_notify(cx);
        }
        s
    }

    /// No fleetd yet: one empty pane until [`AppState::replace_session`].
    pub fn without_session(
        target: Target,
        state_dir: PathBuf,
        config: GuiConfig,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        let (_tx, rx) = async_channel::unbounded();
        let mut s = AppState::new(
            Arc::new(NoSession),
            rx,
            target,
            state_dir,
            config,
            theme,
            cx,
        );
        s.live = false;
        s.panes.clear();
        s.tabs = Tabs::single();
        let pane = s.tabs.focused();
        s.open(pane, None, cx);
        s.refresh_chrome(cx);
        s
    }

    /// Switches to `session` (connected to `target`): the old session
    /// detaches everything, and the target's saved layout is restored,
    /// its panes attached. The target becomes the most recent one.
    pub fn replace_session(
        &mut self,
        session: Arc<dyn SessionApi>,
        ui: async_channel::Receiver<UiEvent>,
        target: Target,
        cx: &mut Context<Self>,
    ) {
        let old = std::mem::replace(&mut self.session, session);
        old.shutdown();
        self.live = true;
        self.session_epoch += 1;
        // The old target's notifications are not about the new one (#242).
        super::attention::withdraw_all(cx);
        self.target = target;
        self.session.set_palette(self.theme.palette);
        self._events = follow(ui, cx);
        (self.project, self.tabs) = view_tabs(&self.gui_state, &self.target);
        self.parked.clear();
        // Projects are the daemon's: the new one lists its own.
        self.projects.clear();
        self.projects_listed = false;
        self.projects_gen += 1;
        self.projects_error = None;
        self.seen_ended.clear();
        self.to_stamp.clear();
        self.restarted.clear();
        self.panes.clear();
        self.diff_panes.clear();
        self.actions = Actions::Unknown;
        // Roles are the daemon's (ADR 0135): the new target lists its own.
        self.roles.clear();
        self.roles_asked.clear();
        self.roles_generation += 1;
        // The old session closed the peek's connection with the rest.
        self.peek = None;
        self.graph_panel = None;
        self.maximized = None;
        self.closed.clear();
        self.disclosure.clear();
        self.titles.clear();
        // The old target's message lines and notice are not the new one's.
        self.message_edges.clear();
        // Its errors too, but a launch config error outlives the first
        // connect.
        self.toasts.clear();
        self.notice_expiry = None;
        if let Some(e) = self.config_error.take() {
            self.toasts.push_error(e, ErrorKind::Plain);
        }
        // The new target's waiting and ended agents are not news.
        self.statuses.clear();
        self.bells.clear();
        self.pending_spawns.clear();
        // The new target's children are not news either.
        self.new_children = NewChildren::default();
        self.alerts = Alerts::default();
        self.since.clear();
        self.exit_toasts = ExitToasts::default();
        self.exit_expiry = None;
        self.celebrating = None;
        self.pane_sync = PaneSync::default();
        self.reconnect_at = None;
        self.update_available = self.session.update_available();
        self.updating = false;
        self.agents = self.session.agents();
        self.refresh_role_chips();
        self.refresh_membership();
        for pane in self.tabs.panes() {
            let agent = self.tabs.agent(pane);
            self.open(pane, agent, cx);
        }
        let target = self.target.clone();
        push_recent(
            &mut self.gui_state.recent_targets,
            target,
            MAX_RECENT_TARGETS,
        );
        self.schedule_save(cx);
        self.refresh_chrome(cx);
        cx.notify();
    }

    /// Detaches everything (at quit).
    pub fn shutdown_session(&self) {
        self.session.shutdown();
    }

    /// A fleetd is connected.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// The control connection is down and being retried.
    pub fn is_reconnecting(&self) -> bool {
        self.reconnect_at.is_some()
    }

    /// Changes whenever the session (and so the layout) is replaced.
    pub fn session_epoch(&self) -> u64 {
        self.session_epoch
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// Makes `state` the process-wide app state.
    pub fn install(state: Entity<AppState>, cx: &mut App) {
        cx.set_global(AppGlobal(state));
    }

    pub fn global(cx: &App) -> Option<Entity<AppState>> {
        cx.try_global::<AppGlobal>().map(|g| g.0.clone())
    }

    /// The shown tab's layout.
    pub fn layout(&self) -> &Layout {
        self.tabs.layout()
    }

    pub fn tabs(&self) -> &Tabs {
        &self.tabs
    }

    /// The shown tab's focused pane.
    pub fn focused(&self) -> PaneId {
        self.tabs.focused()
    }

    pub fn pane_view(&self, pane: PaneId) -> Option<&Entity<PaneView>> {
        self.panes.get(&pane)
    }

    /// The peek's agent and view, while one is open (ADR 0103).
    pub fn peek(&self) -> Option<(u64, &Entity<PaneView>)> {
        self.peek.as_ref().map(|(id, v)| (*id, v))
    }

    /// Peeks at `agent_id`: one peek at a time, so one already open
    /// closes first. Nothing in the layout changes.
    pub(super) fn open_peek(&mut self, agent_id: u64, cx: &mut Context<Self>) -> Entity<PaneView> {
        self.close_peek(cx);
        let model = self.session.open_peek(agent_id);
        let sink: Arc<dyn InputSink> = self.session.clone();
        let config = self.pane_config();
        let view = cx.new(|cx| {
            let mut v = PaneView::new(PEEK_PANE, model, sink, &config, cx);
            v.headless = true;
            v
        });
        self.peek = Some((agent_id, view.clone()));
        cx.notify();
        view
    }

    /// Closes the peek's connection (never the agent).
    pub(super) fn close_peek(&mut self, cx: &mut Context<Self>) {
        if self.peek.take().is_some() {
            self.session.close_pane(PEEK_PANE);
            cx.notify();
        }
    }

    /// The graph panel's agent and view, while it is open (ADR 0105).
    pub fn graph_panel(&self) -> Option<(u64, &Entity<PaneView>)> {
        self.graph_panel.as_ref().map(|(id, v)| (*id, v))
    }

    /// Opens the graph's terminal panel on `agent_id`, or, already open,
    /// shows `agent_id` in it on the same connection (detaching the agent
    /// it showed). Nothing in the layout changes.
    pub(super) fn show_in_graph_panel(
        &mut self,
        agent_id: u64,
        cx: &mut Context<Self>,
    ) -> Entity<PaneView> {
        if let Some((shown, view)) = &mut self.graph_panel {
            if *shown != agent_id {
                *shown = agent_id;
                self.session.attach(GRAPH_PANEL_PANE, agent_id);
                cx.notify();
            }
            return view.clone();
        }
        let model = self.session.open_graph_panel(agent_id);
        let sink: Arc<dyn InputSink> = self.session.clone();
        let config = self.pane_config();
        let view = cx.new(|cx| {
            let mut v = PaneView::new(GRAPH_PANEL_PANE, model, sink, &config, cx);
            v.headless = true;
            v
        });
        self.graph_panel = Some((agent_id, view.clone()));
        cx.notify();
        view
    }

    /// Closes the graph panel's connection (never the agent).
    pub(super) fn close_graph_panel(&mut self, cx: &mut Context<Self>) {
        if self.graph_panel.take().is_some() {
            self.session.close_pane(GRAPH_PANEL_PANE);
            cx.notify();
        }
    }

    /// The panes' font size, zoom included (the peek shrinks from it).
    pub(super) fn pane_font_size(&self) -> f32 {
        self.pane_config().font_size
    }

    pub fn gui_state(&self) -> &GuiState {
        &self.gui_state
    }

    /// The sidebar groups this target shows collapsed.
    pub fn collapsed_groups(&self) -> BTreeSet<String> {
        self.gui_state
            .collapsed_groups
            .get(&self.target_key())
            .cloned()
            .unwrap_or_default()
    }

    /// Collapses or expands the sidebar group `title`, remembered per
    /// target.
    pub fn toggle_group(&mut self, title: &str, cx: &mut Context<Self>) {
        let key = self.target_key();
        let set = self
            .gui_state
            .collapsed_groups
            .entry(key.clone())
            .or_default();
        toggle_collapsed(set, title);
        if set.is_empty() {
            self.gui_state.collapsed_groups.remove(&key);
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// What the user opened or closed in the sidebar tree.
    pub fn disclosure(&self) -> &HashMap<u64, bool> {
        &self.disclosure
    }

    /// Opens or closes the children of agent `id` (which has `children`
    /// rows under it as drawn).
    pub fn toggle_disclosure(&mut self, id: u64, children: usize, cx: &mut Context<Self>) {
        toggle_disclosure(&mut self.disclosure, id, children);
        cx.notify();
    }

    /// What the sidebar groups by (ADR 0085).
    pub fn group_by(&self) -> GroupBy {
        self.gui_state.sidebar_group_by
    }

    /// Groups the sidebar `by` folder or repository, remembered for
    /// every target.
    pub fn set_group_by(&mut self, by: GroupBy, cx: &mut Context<Self>) {
        if self.gui_state.sidebar_group_by == by {
            return;
        }
        self.gui_state.sidebar_group_by = by;
        self.schedule_save(cx);
        cx.notify();
    }

    /// The Settings section shown last (ADR 0163); the first one before
    /// Settings was ever opened.
    pub fn settings_section(&self) -> crate::core::settings::Section {
        self.gui_state.settings_section.unwrap_or_default()
    }

    /// Remembers `section` as the Settings section shown last. Nothing
    /// is drawn from it, so no view is notified.
    pub fn set_settings_section(
        &mut self,
        section: crate::core::settings::Section,
        cx: &mut Context<Self>,
    ) {
        if self.gui_state.settings_section != Some(section) {
            self.gui_state.settings_section = Some(section);
            self.schedule_save(cx);
        }
    }

    /// The Settings window's last frame (ADR 0163), if it was ever open.
    pub fn settings_frame(&self) -> Option<&crate::core::state::SavedFrame> {
        self.gui_state.settings_frame.as_ref()
    }

    /// Remembers the Settings window's frame.
    pub fn set_settings_frame(
        &mut self,
        frame: crate::core::state::SavedFrame,
        cx: &mut Context<Self>,
    ) {
        if self.gui_state.settings_frame.as_ref() != Some(&frame) {
            self.gui_state.settings_frame = Some(frame);
            self.schedule_save(cx);
        }
    }

    /// The error shown: the most recent one not yet dismissed.
    pub fn error(&self) -> Option<&str> {
        self.toasts.top_error()
    }

    /// Who wrote to whom lately on the current target (graph view).
    pub fn message_edges(&self) -> &[crate::core::message_lines::Edge] {
        &self.message_edges
    }

    pub fn notice(&self) -> Option<&str> {
        self.toasts.notice().map(|n| n.text.as_str())
    }

    fn target_key(&self) -> String {
        self.target.to_string()
    }

    fn open(&mut self, pane: PaneId, agent: Option<u64>, cx: &mut Context<Self>) {
        let model = self.session.open_pane(pane, agent);
        let sink: Arc<dyn InputSink> = self.session.clone();
        let config = self.pane_config();
        let view = cx.new(|cx| PaneView::new(pane, model, sink, &config, cx));
        self.panes.insert(pane, view);
    }

    /// Asks the session for message lines (the graph is shown) or stops.
    pub(super) fn watch_message_edges(&mut self, on: bool) {
        self.session.watch_message_edges(on);
        if !on {
            self.message_edges.clear();
        }
    }

    fn apply_events(&mut self, batch: Vec<UiEvent>, cx: &mut Context<Self>) {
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
                        self.show_exits(exited, cx);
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
                        super::bench::agents_listed();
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
                    // A restart the user asked for: its successor is a
                    // user spawn, stamped like one (ADR 0143).
                    if self.restarted.remove(&agent_id)
                        && let Some(new) = replaced_by
                    {
                        self.stamp_later(new);
                    }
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
            self.refresh_membership();
            super::bench::agents_listed();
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
            super::attention::withdraw(&self.target.to_string(), &gone, cx);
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
            super::attention::post(&self.target.to_string(), id, &title, &body, cx);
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
    fn see_focused(&mut self, cx: &mut Context<Self>) {
        if !self.window_active {
            return;
        }
        let Some(id) = self.tabs.agent(self.tabs.focused()) else {
            return;
        };
        super::attention::withdraw(&self.target.to_string(), &[id], cx);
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
    fn notifications_turned(&mut self, on: bool, cx: &mut Context<Self>) {
        self.notify_auth = None;
        if on {
            self.ask_to_notify(cx);
        }
    }

    /// Asks macOS whether fleetd may notify; a refusal, or a run outside
    /// the app bundle, is shown as a notice and next to the Settings
    /// toggle (#243, ADR 0159).
    fn ask_to_notify(&mut self, cx: &mut Context<Self>) {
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
    pub fn set_authorizer(&mut self, authorizer: super::attention::Authorizer) {
        self.authorizer = authorizer;
    }

    /// Tells each pane its number, agent and connection facts.
    fn refresh_chrome(&mut self, cx: &mut Context<Self>) {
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
                question: row.and_then(|r| open_question(&r.info)),
                show_changes: row.is_some_and(|r| can_show_changes(&r.info, &self.actions)),
            };
            if let Some(view) = self.panes.get(&pane) {
                view.update(cx, |v, cx| v.set_chrome(chrome, cx));
            }
        }
    }

    /// The layout changed: redraw, and save it after [`SAVE_DEBOUNCE`].
    fn layout_changed(&mut self, cx: &mut Context<Self>) {
        // Unconnected, the layout is a placeholder: the target's saved one stays.
        if self.live {
            self.record_tabs();
            self.schedule_save(cx);
        }
        self.refresh_chrome(cx);
        self.see_focused(cx);
        cx.notify();
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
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
        if !std::mem::take(&mut self.dirty) {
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
    pub(super) fn terminal_request(&self, cwd: String) -> SpawnRequest {
        let shell = std::env::var("SHELL").ok();
        let infos: Vec<_> = self.agents.iter().map(|r| r.info.clone()).collect();
        new_terminal(&self.target, shell.as_deref(), cwd, &live_names(&infos))
    }

    /// Where something started next to `pane` runs: its agent's folder,
    /// else the last-used one, else home (a remote daemon's own directory,
    /// as it is unknown here).
    pub(super) fn start_dir(&self, pane: PaneId) -> String {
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
    pub(super) fn pane_filled(&self, pane: PaneId) -> bool {
        self.tabs.agent(pane).is_some() || self.pane_sync.is_starting(pane)
    }

    /// The agents some pane of the shown tab shows.
    pub(super) fn on_screen(&self) -> HashSet<u64> {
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
    pub(super) fn spawn_dir(&self, dir: &str) -> String {
        match self.target {
            Target::Local => real_dir(dir),
            Target::Ssh { .. } => dir.to_owned(),
        }
    }

    /// `~` is the home directory for a local daemon; remote paths are the
    /// remote host's, passed as typed.
    fn expand(&self, dir: &str) -> String {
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
        self.restarted.insert(agent_id);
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

    /// Answers `agent_id`'s open question (ADR 0078).
    pub fn answer(&self, agent_id: u64, question: u64, text: String) {
        self.session.answer(agent_id, question, text);
    }

    /// A job reading `agent_id`'s output as plain text (ADR 0086).
    pub(super) fn read_output(&self, agent_id: u64) -> OutputJob {
        self.session.read_output(agent_id)
    }

    /// A job searching every agent's output (ADR 0098).
    pub(super) fn search_output(&self, query: String, case_sensitive: bool) -> SearchJob {
        self.session.search_output(query, case_sensitive)
    }

    /// Forgets these agents (fleetd refuses running ones).
    pub(super) fn forget_all(&self, ids: Vec<u64>) {
        if !ids.is_empty() {
            self.session.forget(ids);
        }
    }

    /// An agent's OSC 52 copy (ADR 0168): onto the clipboard with a notice
    /// naming the agent, so none changes it unseen; dropped when
    /// `[gui] agent_clipboard` is off.
    fn agent_copied(&mut self, agent: Option<u64>, text: String, cx: &mut Context<Self>) {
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
    pub(super) fn show_error(&mut self, text: String, cx: &mut Context<Self>) {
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
                self.restarted.insert(agent);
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

    /// The GUI's own command presets (ADR 0084): `[gui] presets`, else
    /// the agents found on `PATH`, looked for once per target on first use
    /// (a few `stat`s, never per frame). Only the fallback for a daemon
    /// from before roles (ADR 0135).
    fn local_presets(&mut self) -> Vec<Preset> {
        if let Some(presets) = &self.config.presets {
            return usable(presets);
        }
        match &self.detected_presets {
            Some((target, presets)) if *target == self.target => presets.clone(),
            _ => {
                let path = std::env::var_os("PATH").unwrap_or_default();
                let found = detect_presets(&self.target, &path, &self.home);
                self.detected_presets = Some((self.target.clone(), found.clone()));
                found
            }
        }
    }

    /// The roles as last listed from `dir` (its project roles are its
    /// checkout's), if they were.
    pub fn roles_for(&self, dir: &str) -> Option<&ListedRoles> {
        self.roles.get(dir.trim())
    }

    /// Each agent's role chip text (its `fleet.role`, ADR 0135), made when
    /// the list changes, not per frame.
    pub fn role_chips(&self) -> &HashMap<u64, gpui::SharedString> {
        &self.role_chips
    }

    fn refresh_role_chips(&mut self) {
        self.role_chips = self
            .agents
            .iter()
            .filter_map(|r| {
                crate::core::roles::role_of(&r.info)
                    .map(|role| (r.info.id, gpui::SharedString::from(role.to_owned())))
            })
            .collect();
    }

    /// The roles as last listed from `dir`, or none yet (empty), and the
    /// list's [`ListedRoles::seq`] (0: none).
    pub fn roles_in(&self, dir: &str) -> (Arc<Roles>, u64) {
        match self.roles_for(dir) {
            Some(l) => (Arc::clone(&l.roles), l.seq),
            None => {
                static NONE: std::sync::OnceLock<Arc<Roles>> = std::sync::OnceLock::new();
                (Arc::clone(NONE.get_or_init(Arc::default)), 0)
            }
        }
    }

    /// How many role lists arrived this session: a list whose
    /// [`ListedRoles::seq`] is above a view's count arrived after it opened.
    pub fn roles_seq(&self) -> u64 {
        self.roles_seq
    }

    /// Bumped each time a list changes: views showing roles follow.
    pub fn roles_generation(&self) -> u64 {
        self.roles_generation
    }

    /// Lists the roles again from `dir` (where project roles are looked
    /// up; `""` for none), each folder's list kept apart. Cheap, so every
    /// opening of a view that shows roles asks (a hand edit shows at the
    /// next open); never at launch. A daemon from before roles gives the
    /// GUI's own presets; a failure too, with a note.
    pub fn fetch_roles(&mut self, dir: &str, cx: &mut Context<Self>) {
        let key = dir.trim().to_owned();
        let job = self.session.list_roles(self.expand(&key));
        let epoch = self.session_epoch;
        self.roles_asks += 1;
        let asked = self.roles_asks;
        self.roles_asked.insert(key.clone(), asked);
        cx.spawn(async move |this, cx| {
            let listed = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |s, cx| {
                if s.session_epoch != epoch || s.roles_asked.get(&key) != Some(&asked) {
                    return;
                }
                let roles = match listed {
                    Ok(RolesReply::Listed(list)) => Roles::from_list(list),
                    Ok(RolesReply::Unsupported) => Roles::fallback(&s.local_presets()),
                    Err(e) => {
                        eprintln!("fleet-gui: cannot list roles: {e}");
                        Roles::unlisted(&s.local_presets(), &e)
                    }
                };
                s.set_roles_for(&key, roles, cx);
            });
        })
        .detach();
    }

    /// Sets the roles as listed from `dir`.
    pub fn set_roles_for(&mut self, dir: &str, roles: Roles, cx: &mut Context<Self>) {
        // A handful of folders per session; a runaway list starts over.
        if self.roles.len() >= MAX_ROLE_LISTS {
            self.roles.clear();
        }
        self.roles_seq += 1;
        let seq = self.roles_seq;
        let key = dir.trim().to_owned();
        let same = self.roles.get(&key).is_some_and(|l| *l.roles == roles);
        match self.roles.get_mut(&key) {
            // The same list: only its arrival is newer.
            Some(l) if same => l.seq = seq,
            _ => {
                self.roles.insert(
                    key,
                    ListedRoles {
                        roles: Arc::new(roles),
                        seq,
                    },
                );
            }
        }
        // A view waiting for a fresh list follows even an unchanged one.
        self.roles_generation += 1;
        cx.notify();
    }

    /// Spawns a role into the focused pane at its size (ADR 0135), as
    /// [`AppState::spawn`].
    pub fn spawn_role(
        &mut self,
        req: fleet_proto::SpawnRole,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pane = self.tabs.focused();
        self.terminal_in(pane, cx);
        let (cols, rows) = self
            .panes
            .get(&pane)
            .and_then(|v| v.read(cx).grid())
            .unwrap_or((80, 24));
        let cwd = self.expand(&req.cwd);
        let from_dir = self.expand(&req.from_dir);
        let recent = if cwd.is_empty() {
            from_dir.clone()
        } else {
            cwd.clone()
        };
        let req = fleet_proto::SpawnRole {
            cwd: self.spawn_dir(&cwd),
            from_dir,
            ..req
        };
        self.session.spawn_role(req, cols, rows, pane)?;
        self.pane_sync.spawn_started(pane, recent);
        self.refresh_chrome(cx);
        cx.notify();
        Ok(())
    }

    /// A job reading `agent_id`'s role snapshot (Duplicate, Save as role).
    pub fn agent_role_job(&self, agent_id: u64) -> AgentRoleJob {
        self.session.agent_role(agent_id)
    }

    /// A job writing a user role (Save as role).
    pub fn save_role_job(&self, req: fleet_proto::SaveRole) -> SaveRoleJob {
        self.session.save_role(req)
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

    pub fn config(&self) -> &GuiConfig {
        &self.config
    }

    /// The theme the windows draw with.
    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Settings changes: the changed keys are written to `config.toml`,
    /// then take effect at once (the panes' font and Option as Meta here;
    /// the window's look and motion follow through its observer). Nothing
    /// changes if the file cannot be written.
    pub fn change_settings(
        &mut self,
        changes: Vec<Change>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut next = self.config.clone();
        let keys: Vec<&str> = changes
            .into_iter()
            .filter_map(|c| c.apply(&mut next))
            .collect();
        if keys.is_empty() {
            return Ok(());
        }
        save_changes(&self.state_dir, &next, &keys)
            .map_err(|e| format!("cannot save the settings: {e}"))?;
        if keys.contains(&"theme") {
            super::native::set_app_appearance(next.theme);
        }
        self.set_config(next, cx);
        Ok(())
    }

    /// Settings' Reset to default (#259): these keys go back to their
    /// defaults and are removed from `[gui]` (comments stay), then take
    /// effect at once. Nothing changes if the file cannot be written.
    pub fn reset_settings(&mut self, keys: &[&str], cx: &mut Context<Self>) -> Result<(), String> {
        let mut next = self.config.clone();
        for key in keys {
            if let Some(change) = default_change(key) {
                change.apply(&mut next);
            }
        }
        remove_gui_keys(&self.state_dir, keys)
            .map_err(|e| format!("cannot save the settings: {e}"))?;
        if next == self.config {
            return Ok(());
        }
        if next.theme != self.config.theme {
            super::native::set_app_appearance(next.theme);
        }
        self.set_config(next, cx);
        Ok(())
    }

    /// Reads `config.toml` again (the Settings window opening): edits made
    /// to the file meanwhile take effect. A malformed file is left for the
    /// next launch to report; the settings in use stay.
    pub fn reload_config(&mut self, cx: &mut Context<Self>) {
        if let Ok(c) = load_config(&self.state_dir)
            && c != self.config
        {
            if c.theme != self.config.theme {
                super::native::set_app_appearance(c.theme);
            }
            self.set_config(c, cx);
        }
    }

    fn set_config(&mut self, config: GuiConfig, cx: &mut Context<Self>) {
        let turned =
            (config.notifications != self.config.notifications).then_some(config.notifications);
        self.config = config;
        if let Some(on) = turned {
            self.notifications_turned(on, cx);
        }
        self.apply_pane_config(cx);
        // Focus mode dims the panes without focus.
        self.refresh_chrome(cx);
        cx.notify();
    }

    /// The exit toasts shown, oldest first.
    pub fn exit_toasts(&self) -> impl Iterator<Item = &ExitNote> {
        self.exit_toasts.items()
    }

    /// Agents that exited just now: a toast each (with Restart), and the
    /// celebration for a success when it is turned on. Toasts whose agent
    /// was restarted or removed meanwhile go.
    fn show_exits(&mut self, exited: Vec<ExitNote>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = !exited.is_empty();
        for note in exited {
            if feedback::celebrates(self.config.celebrate, &note) {
                super::native::play_sound(super::native::CELEBRATION_SOUND);
                self.celebrating = Some((note.agent_id, now));
            }
            self.exit_toasts.push(note, now);
        }
        changed |= self.exit_toasts.prune(&self.agents, now);
        if changed {
            self.schedule_exit_expiry(cx);
            cx.notify();
        }
    }

    /// The config the panes follow: the settings, with the zoomed size.
    fn pane_config(&self) -> GuiConfig {
        GuiConfig {
            font_size: self.zoom.size(self.config.font_size),
            ..self.config.clone()
        }
    }

    fn apply_pane_config(&mut self, cx: &mut Context<Self>) {
        let config = self.pane_config();
        for view in self.panes.values() {
            view.update(cx, |v, cx| v.apply_config(&config, cx));
        }
        let font = super::fonts::terminal_font(&config.font_family, cx);
        for view in self.diff_panes.values() {
            view.update(cx, |v, cx| {
                v.set_font(font.clone(), px(config.font_size), cx)
            });
        }
    }

    /// ⌘+ / ⌘− / ⌘0: every pane's font follows at once (the next layout
    /// reflows the grid and resizes the agents). Not saved.
    pub fn zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if self.zoom.apply(zoom, self.config.font_size) {
            self.apply_pane_config(cx);
            cx.notify();
        }
    }

    /// Wakes once, when the oldest exit toast is due to go.
    fn schedule_exit_expiry(&mut self, cx: &mut Context<Self>) {
        self.exit_expiry = self.exit_toasts.next_expiry().map(|at| {
            cx.spawn(async move |this, cx| {
                let wait = at.saturating_duration_since(Instant::now());
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |s, cx| {
                    // The timer waited until `at`: prune as of then at least.
                    if s.exit_toasts.prune(&s.agents, Instant::now().max(at)) {
                        cx.notify();
                    }
                    s.schedule_exit_expiry(cx);
                });
            })
        });
    }

    /// The exit toast's ✕.
    pub fn dismiss_exit(&mut self, agent_id: u64, cx: &mut Context<Self>) {
        if self.exit_toasts.dismiss(agent_id) {
            self.schedule_exit_expiry(cx);
            cx.notify();
        }
    }

    /// The exit toast's Restart: the agent again (panes showing it
    /// follow), and the toast goes.
    pub fn restart_from_toast(&mut self, agent_id: u64, cx: &mut Context<Self>) {
        self.restart(agent_id);
        self.dismiss_exit(agent_id, cx);
    }

    /// The terminal font size the panes show (the configured one, zoomed).
    pub fn shown_font_size(&self) -> f32 {
        self.zoom.size(self.config.font_size)
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        self.session.set_palette(theme.palette);
        cx.set_global(theme);
        cx.notify();
    }

    /// Shows a config error from launch (also after the first connect).
    pub fn set_config_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.config_error = Some(message.clone());
        self.toasts.push_error(message, ErrorKind::Plain);
        cx.notify();
    }

    /// The error toast's ✕: the error shown goes, the next one (and any
    /// notice) stays.
    pub(super) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        if self.toasts.dismiss_error() {
            cx.notify();
        }
    }

    /// The notice's ✕ (or its "Show in Settings").
    pub(super) fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        if self.toasts.dismiss_notice() {
            self.notice_expiry = None;
            cx.notify();
        }
    }

    /// Escape: closes the top toast (the error shown, else the notice).
    /// False if none showed, so the key goes on.
    pub(super) fn dismiss_top_toast(&mut self, cx: &mut Context<Self>) -> bool {
        match self.toasts.top() {
            Some(Top::Error) => self.dismiss_error(cx),
            Some(Top::Notice) => self.dismiss_notice(cx),
            None => return false,
        }
        true
    }

    /// The live agents' names, which a generated name avoids.
    pub(super) fn live_names(&self) -> Vec<String> {
        let infos: Vec<_> = self.agents.iter().map(|r| r.info.clone()).collect();
        live_names(&infos).into_iter().map(str::to_owned).collect()
    }
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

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
    fn pane_agent(&self, pane: PaneId) -> Option<u64> {
        self.tabs.agent(pane).or_else(|| self.parked.agent(pane))
    }

    fn set_pane_agent(&mut self, pane: PaneId, agent: Option<u64>) {
        if self.tabs.tab_of(pane).is_some() {
            self.tabs.set_agent(pane, agent);
        } else {
            self.parked.set_agent(pane, agent);
        }
    }

    /// Writes every opened view's tabs (diff panes left out) and the view
    /// shown into the saved state.
    fn record_tabs(&mut self) {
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
    fn refresh_membership(&mut self) {
        self.membership.update(&self.agents, &self.projects);
        self.refresh_project_rows();
        self.refresh_badges();
    }

    fn refresh_project_rows(&mut self) {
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

    fn refresh_badges(&mut self) {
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
                    Ok(ps) => {
                        s.projects_error = None;
                        s.set_projects(ps, cx);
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
    fn no_projects(&mut self, cx: &mut Context<Self>) {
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

    /// The user's spawn `agent` landed: it gets `project=` once listed.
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
    fn stamp_spawns(&mut self) {
        if self.to_stamp.is_empty() || !self.projects_listed {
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
        let font = super::fonts::terminal_font(&config.font_family, cx);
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
        let font = super::fonts::terminal_font(&config.font_family, cx);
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
    pub(super) fn bench_open_diff(
        &mut self,
        view: &fleet_proto::DiffView,
        at: std::time::Instant,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let pane = self.tabs.split_toward(self.tabs.focused(), Dir::Right)?;
        let config = self.pane_config();
        let font = super::fonts::terminal_font(&config.font_family, cx);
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
    fn terminal_in(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if self.diff_panes.remove(&pane).is_some() {
            self.open(pane, None, cx);
        }
    }

    /// Shown diff panes refresh once when their agent turns waiting, done
    /// or ended (`now` is the new statuses).
    fn refresh_diffs_on(&mut self, now: &HashMap<u64, AgentStatus>, cx: &mut Context<Self>) {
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
