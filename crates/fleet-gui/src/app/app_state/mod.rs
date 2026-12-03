//! What outlives the window (the app is resident): the session, the
//! layout, the panes and the saved state. [`AppState`] is a gpui global
//! entity; the [`Workspace`](super::workspace::Workspace) window draws it.

mod actions;
mod agents;
mod events;
mod finished;
#[cfg(test)]
pub use finished::CLOSE_GRACE;
mod panes;
mod projects;
mod roles;
mod session_api;
mod settings;

pub use session_api::*;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fleet_client::projects::Project;
use fleet_proto::PendingSpawn;
use gpui::{App, AppContext, Context, Entity, Global, Task, WindowHandle};

use super::diff_pane::DiffPane;
use super::pane_view::{InputSink, PaneView};
use super::theme::Theme;
use super::workspace::Workspace;
use crate::core::config::GuiConfig;
use crate::core::feedback::ExitToasts;
use crate::core::graph_panel::GRAPH_PANEL_PANE;
use crate::core::layout::Layout;
use crate::core::needs_you::Since;
use crate::core::new_children::NewChildren;
use crate::core::pane::PaneModel;
use crate::core::pane_sync::PaneSync;
use crate::core::peek::PEEK_PANE;
use crate::core::projects::{Badge, Membership, Parked, View};
use crate::core::question::{Answered, ShownQuestion};
use crate::core::roles::{Preset, Roles};
use crate::core::session::{AgentRow, PaneId, UiEvent};
use crate::core::shortcuts::ClosedPanes;
use crate::core::sidebar::{GroupBy, toggle_collapsed};
use crate::core::sidebar_tree::toggle_disclosure;
use crate::core::state::{GuiState, MAX_RECENT_TARGETS, TreeChoices, push_recent};
use crate::core::status::{AgentStatus, Alerts, NotifyAuth};
use crate::core::tabs::Tabs;
use crate::core::target::Target;
use crate::core::toasts::{ErrorKind, Toasts};
use crate::core::worktree::Actions;
use crate::core::zoom::FontZoom;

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

fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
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
    /// sidebar, for the current target; kept in `gui_state` (ADR 0192).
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
    /// Cleanly finished agents whose panes close, and when (ADR 0194).
    finished_to_close: Vec<(u64, Instant)>,
    finished_close: Option<Task<()>>,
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
    /// Each agent's open question, shown (ADR 0190): made when the list
    /// changes, so drawing one allocates nothing (#227).
    questions: HashMap<u64, Arc<ShownQuestion>>,
    /// Answers sent and not yet closed by fleetd (ADR 0190).
    answered: Answered,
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
    /// The daemon stamps `project` on the user's spawns itself
    /// (`projects.ls`'s `stamps_at_spawn`, ADR 0144): the GUI does not.
    daemon_stamps: bool,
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
        let disclosure = gui_state
            .tree_disclosure
            .get(&target.to_string())
            .map(TreeChoices::to_map)
            .unwrap_or_default();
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
            disclosure,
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
            finished_to_close: Vec::new(),
            finished_close: None,
            celebrating: None,
            pane_sync: PaneSync::default(),
            detected_presets: None,
            roles: HashMap::new(),
            role_chips: HashMap::new(),
            questions: HashMap::new(),
            answered: Answered::default(),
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
            daemon_stamps: false,
            _events: events,
        };
        s.refresh_role_chips();
        s.refresh_questions();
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
        self.daemon_stamps = false;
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
        self.disclosure = self
            .gui_state
            .tree_disclosure
            .get(&self.target_key())
            .map(TreeChoices::to_map)
            .unwrap_or_default();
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
        self.finished_to_close.clear();
        self.finished_close = None;
        self.celebrating = None;
        self.pane_sync = PaneSync::default();
        self.reconnect_at = None;
        self.update_available = self.session.update_available();
        self.updating = false;
        self.agents = self.session.agents();
        self.refresh_role_chips();
        self.refresh_questions();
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

    /// Opens or folds the children of agent `id` (`open_now`: they are
    /// drawn), remembered per target across launches (ADR 0192). Agents
    /// no longer listed leave the saved choices.
    pub fn toggle_disclosure(&mut self, id: u64, open_now: bool, cx: &mut Context<Self>) {
        toggle_disclosure(&mut self.disclosure, id, open_now);
        let agents = &self.agents;
        let listed = |id: u64| agents.iter().any(|r| r.info.id == id);
        self.disclosure.retain(|id, _| listed(*id));
        let choices = TreeChoices::from_map(&self.disclosure, &listed);
        let key = self.target_key();
        if choices.is_empty() {
            self.gui_state.tree_disclosure.remove(&key);
        } else {
            self.gui_state.tree_disclosure.insert(key, choices);
        }
        self.schedule_save(cx);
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
}
