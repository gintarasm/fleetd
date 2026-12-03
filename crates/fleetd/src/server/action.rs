//! Modules in the server (ADR 0092, M4 spec §2): `ListActions`,
//! `RunAction`, and the [`Host`] that reaches the node for a module.
//!
//! The registry holds the built-in modules and the enabled installed ones,
//! built on first use (`ListActions`, `RunAction`, a user's spawn asking
//! the spawn hooks), never at startup, and replaced whole by `fleet module`
//! changes and `config.toml` saves ([`Actions`]). Each `RunAction` runs on
//! a task of its own, as the caller, so a slow action does not block the
//! connection (like `Wait`): at most [`MAX_PER_CONNECTION`] per connection
//! and [`MAX_PER_DAEMON`] per daemon run at once, more wait their turn.
//! The task is not a request in flight (it never holds off a restart);
//! each host call that changes the node is admitted on its own instead, and
//! refused while fleetd is restarting. Closing the connection cancels the
//! action at its next host call ([`CancelFlag`]), and withdraws a spawn
//! waiting for approval; the task is not aborted, so the module can roll
//! back what it did.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::Duration;

use fleet_module::git_worktree::{GitWorktree, Settings, SettingsSource};
use fleet_module::package::install;
use fleet_module::package::{Code, LOCAL_NODE, ManifestModule};
use fleet_module::projects::Projects;
use fleet_module::{
    ActionError, BoxFuture, Caller, CancelFlag, DirEntry, DirListing, EntryKind, ExecOutput,
    ExecRequest, Faults, FileData, Host, HostResult, Labels, ListDirRequest, Live, Module,
    PaneCommand, Params, ReadFileRequest, Registry, Storage,
};
use fleet_module_host::{Limits, SubprocessModule, WasmModule};
use fleet_node::approval as node_approval;
use fleet_node::lease::now_ms;
use fleet_node::node::{Node, ROLE_LABEL};
use fleet_node::primitives;
use fleet_node::roles::RoleStamp;
use fleet_node::scope::{Caller as NodeCaller, FORBIDDEN_PREFIX, Reach, forbidden};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionList, ActionResult, AgentInfo, AgentState, Forgotten, Frame, ParamSpec, ParamValue,
    Response, RunAction, SpawnAgent, StringList, StringMap, response,
};
use tokio::sync::{Semaphore, mpsc, watch};
use tracing::{info, warn};

use super::{Shared, error};
use crate::approval::MAX_PENDING_PER_AGENT;

/// Actions one connection runs at once; more wait.
pub(super) const MAX_PER_CONNECTION: usize = 4;
/// Actions the daemon runs at once; more wait.
pub(super) const MAX_PER_DAEMON: usize = 16;

/// The built-in modules (ADR 0180 §6): native code, each declared by its
/// compiled-in manifest (`fleet_module::builtin`), in that list's order.
/// They go through the same registry, capability checks and host as the
/// installed modules that follow them. git-worktree (ADR 0093) reads
/// `[modules.git-worktree]` from `config` each time an action runs.
fn builtin_modules(config: &Path) -> Vec<Arc<dyn Module>> {
    let config = config.to_path_buf();
    let settings: SettingsSource = Arc::new(move || Settings {
        config: std::fs::read_to_string(&config).ok(),
        home: std::env::var("HOME").unwrap_or_default(),
    });
    vec![
        Arc::new(GitWorktree::new(settings)),
        Arc::new(Projects::on_this_host()),
    ]
}

/// The nodes a `node` param or setting may name (until M6, the controller).
const NODES: &[&str] = &[LOCAL_NODE];

/// What a registry starts from in tests, instead of the built-ins.
#[cfg(test)]
type Builtins = Box<dyn Fn() -> Vec<Arc<dyn Module>> + Send + Sync>;

/// An installed module loaded from its folder, or why not.
type Loading = Result<Arc<dyn Module>, String>;

/// `config.toml` as last seen: a save changes at least one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
    ino: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        len: m.len(),
        mtime: m.mtime(),
        mtime_nsec: m.mtime_nsec(),
        ino: m.ino(),
    })
}

/// An installed package (in `dir`, with content hash `hash`) as a module:
/// a [`WasmModule`] when `[core]` names a component (built from the bytes
/// that were hashed; nothing is compiled until its first call, ADR 0183
/// §8), a [`SubprocessModule`] when it names a command (started on its
/// first call, after checking the folder's hash again, ADR 0184), else
/// manifest-only.
fn module_of(installed: install::Installed, dir: PathBuf, hash: String) -> Loading {
    if let Some(wasm) = installed.wasm {
        return WasmModule::new(installed.package, wasm, Limits::default())
            .map(|m| Arc::new(m) as Arc<dyn Module>);
    }
    if matches!(installed.package.core.code, Code::Command(_)) {
        return SubprocessModule::new(installed.package, dir, Limits::default())
            .map(|m| Arc::new(m.with_hash(hash)) as Arc<dyn Module>);
    }
    Ok(Arc::new(ManifestModule::new(installed.package)))
}

/// One build of the live registry (slice 4): the built-ins plus the
/// enabled installed modules, and their settings as read for it. A call
/// keeps the build it started on to the end.
pub(super) struct Loaded {
    /// `Err` only when a built-in is malformed, which a test catches
    /// before it ships.
    pub(super) registry: Result<Registry, String>,
    /// Each module's settings (`[modules.<name>]`), read once per build.
    settings: HashMap<String, Result<Params, String>>,
    /// `config.toml` as read for `settings`; `None` with no module that
    /// declares settings, when it is never looked at.
    config: Option<Option<FileStamp>>,
    /// Enabled installed modules left out of this build, and why.
    problems: HashMap<String, String>,
    /// The installed modules could not be read (built-ins only): the next
    /// use builds again.
    incomplete: bool,
    /// The modules of this build, for tests to tell builds apart.
    #[cfg(test)]
    modules: Vec<Arc<dyn Module>>,
}

impl Loaded {
    fn failed(why: String) -> Loaded {
        Loaded {
            registry: Err(why),
            settings: HashMap::new(),
            config: None,
            problems: HashMap::new(),
            incomplete: true,
            #[cfg(test)]
            modules: Vec::new(),
        }
    }

    /// Module `id` of this build.
    #[cfg(test)]
    pub(super) fn module(&self, id: &str) -> Option<Arc<dyn Module>> {
        self.modules.iter().find(|m| m.id() == id).cloned()
    }

    /// Whether a save of `config.toml` replaces this build.
    #[cfg(test)]
    pub(super) fn watches_config(&self) -> bool {
        self.config.is_some()
    }

    /// Why enabled module `name` is not in this build, if it is not.
    pub(super) fn problem(&self, name: &str) -> Option<&str> {
        self.problems.get(name).map(String::as_str)
    }

    /// Each module's settings as read for this build.
    pub(super) fn settings_map(&self) -> &HashMap<String, Result<Params, String>> {
        &self.settings
    }

    fn settings_of(&self, module: &str) -> Result<Params, String> {
        self.settings
            .get(module)
            .cloned()
            .unwrap_or(Ok(Params::default()))
    }
}

/// `config.toml`'s text (`None`: no file), for module settings.
fn read_config(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("config.toml: {e}")),
    }
}

/// The daemon's modules: the live registry and the daemon-wide limit.
///
/// The registry is built on first use, never at startup, and replaced
/// whole when a module is added, updated, removed, enabled, disabled or
/// reloaded, and when `config.toml` is saved while a loaded module
/// declares settings (spec §2). Calls in flight keep the build they
/// started on.
pub(super) struct Actions {
    live: Live<Loaded>,
    slots: Arc<Semaphore>,
    /// The modules' faults, kept across builds (ADR 0196).
    pub(super) faults: Arc<Faults>,
    /// The node's `config.toml`, which modules read their settings from.
    config: PathBuf,
    /// Where installed modules are (`<state_dir>/modules`).
    modules_dir: PathBuf,
    #[cfg(test)]
    preset: Mutex<Option<Builtins>>,
    #[cfg(test)]
    builds: std::sync::atomic::AtomicUsize,
}

impl Actions {
    pub(super) fn new(config: PathBuf) -> Actions {
        let state_dir = config.parent().map(Path::to_path_buf).unwrap_or_default();
        Actions {
            live: Live::new(),
            slots: Arc::new(Semaphore::new(MAX_PER_DAEMON)),
            faults: Arc::default(),
            modules_dir: install::modules_dir(&state_dir),
            config,
            #[cfg(test)]
            preset: Mutex::new(None),
            #[cfg(test)]
            builds: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The current build, unless it is stale: incomplete, or a save of
    /// `config.toml` replaced it (one `stat`, only while a loaded module
    /// declares settings). Never builds.
    pub(super) fn current(&self) -> Option<Arc<Loaded>> {
        let loaded = self.live.current()?;
        let stale = loaded.incomplete
            || loaded
                .config
                .is_some_and(|seen| file_stamp(&self.config) != seen);
        if stale {
            self.live.retire(&loaded);
            return None;
        }
        Some(loaded)
    }

    /// The current build, built now if there is none (reading the node's
    /// store and hashing the enabled modules' folders). Blocking.
    pub(super) fn loaded(&self, node: &Node) -> Arc<Loaded> {
        match self.current() {
            Some(loaded) => loaded,
            None => self.live.get_or_build(|| self.build(node)),
        }
    }

    /// [`Actions::loaded`] from a task: a build runs on the blocking pool.
    /// Module events follow the build it returns (ADR 0185).
    pub(super) async fn loaded_async(shared: &Arc<Shared>, node: &Arc<Node>) -> Arc<Loaded> {
        let loaded = match shared.actions.current() {
            Some(loaded) => loaded,
            None => {
                let (s, n) = (Arc::clone(shared), Arc::clone(node));
                match tokio::task::spawn_blocking(move || s.actions.loaded(&n)).await {
                    Ok(loaded) => loaded,
                    Err(e) => {
                        return Arc::new(Loaded::failed(format!("loading modules failed: {e}")));
                    }
                }
            }
        };
        shared.events.follow(shared, node, &loaded);
        loaded
    }

    /// Builds the registry again now and swaps it in. Blocking.
    pub(super) fn rebuild(&self, node: &Node) -> Arc<Loaded> {
        self.live.rebuild(|| self.build(node))
    }

    /// Drops the current build: the next use builds one.
    pub(super) fn invalidate(&self) {
        self.live.invalidate();
    }

    fn builtins(&self) -> Vec<Arc<dyn Module>> {
        #[cfg(test)]
        if let Some(preset) = &*self.preset.lock().unwrap() {
            return preset();
        }
        builtin_modules(&self.config)
    }

    /// The enabled installed modules, each loaded from its folder after
    /// checking its hash (ADR 0182 §6), or why not; `None` when the store
    /// could not be read (logged).
    fn installed(&self, node: &Node) -> Option<Vec<(String, Loading)>> {
        let records = match node.modules() {
            Ok(records) => records,
            Err(e) => {
                warn!(error = %e, "installed modules unreadable");
                return None;
            }
        };
        let loaded = records
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| {
                let module =
                    install::load_installed_code(&self.modules_dir, &r.name, &r.hash, NODES)
                        .and_then(|i| module_of(i, self.modules_dir.join(&r.name), r.hash.clone()));
                (r.name, module)
            })
            .collect();
        Some(loaded)
    }

    fn build(&self, node: &Node) -> Loaded {
        #[cfg(test)]
        self.builds
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut modules = self.builtins();
        if let Err(e) = Registry::new(modules.clone()) {
            warn!(error = %e, "the module registry is malformed");
            return Loaded {
                incomplete: false,
                ..Loaded::failed(e)
            };
        }
        let mut problems = HashMap::new();
        let installed = self.installed(node);
        let incomplete = installed.is_none();
        // One at a time, so a module that clashes with the ones before it
        // (a stamped key, ADR 0144) is left out alone.
        for (name, module) in installed.into_iter().flatten() {
            let fits = module.and_then(|m| {
                let mut with = modules.clone();
                with.push(Arc::clone(&m));
                Registry::new(with).map(|_| m)
            });
            match fits {
                Ok(m) => modules.push(m),
                Err(e) => {
                    warn!(module = %name, error = %e, "module not loaded");
                    problems.insert(name, e);
                }
            }
        }
        let declared: Vec<(String, Vec<ParamSpec>)> = modules
            .iter()
            .map(|m| (m.id().to_owned(), m.settings()))
            .filter(|(_, specs)| !specs.is_empty())
            .collect();
        let (config, settings) = if declared.is_empty() {
            (None, HashMap::new())
        } else {
            // Stamped before reading: a save meanwhile replaces this build.
            // (Two same-length saves within one mtime tick of the stamp
            // look alike until the next save; fine for a hand edit.)
            let stamp = file_stamp(&self.config);
            let text = read_config(&self.config);
            let settings = declared
                .into_iter()
                .map(|(id, specs)| {
                    let read = text.clone().and_then(|text| {
                        fleet_module::settings::read(&id, &specs, text.as_deref(), NODES)
                    });
                    (id, read)
                })
                .collect();
            (Some(stamp), settings)
        };
        Loaded {
            #[cfg(test)]
            modules: modules.clone(),
            registry: Registry::new(modules).map(|r| r.with_faults(Arc::clone(&self.faults))),
            settings,
            config,
            problems,
            incomplete,
        }
    }

    /// Uses `modules` instead of the built-ins (before the first use).
    #[cfg(test)]
    pub(super) fn preset(&self, modules: Vec<Arc<dyn Module>>) {
        self.preset_with(move || modules.clone());
    }

    /// Builds each registry from `modules()` instead of the built-ins
    /// (before the first use).
    #[cfg(test)]
    pub(super) fn preset_with(
        &self,
        modules: impl Fn() -> Vec<Arc<dyn Module>> + Send + Sync + 'static,
    ) {
        assert!(
            self.live.current().is_none(),
            "the registry was already built"
        );
        *self.preset.lock().unwrap() = Some(Box::new(modules));
    }

    /// How many times the registry was built.
    #[cfg(test)]
    pub(super) fn builds(&self) -> usize {
        self.builds.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A connection's actions: its limit, and its end, which cancels them.
pub(super) struct ConnActions {
    slots: Arc<Semaphore>,
    cancel: CancelFlag,
    /// Never sent on: dropped with the connection, which wakes the hosts'
    /// receivers (a spawn waiting for approval is then withdrawn).
    closed: watch::Sender<()>,
}

impl ConnActions {
    pub(super) fn new() -> ConnActions {
        ConnActions {
            slots: Arc::new(Semaphore::new(MAX_PER_CONNECTION)),
            cancel: CancelFlag::default(),
            closed: watch::channel(()).0,
        }
    }
}

impl Drop for ConnActions {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn to_caller(c: NodeCaller) -> Caller {
    match c {
        NodeCaller::User => Caller::User,
        NodeCaller::Agent(a) => Caller::Agent(a),
    }
}

/// An error of the node's as the module sees it: `forbidden:` stays a
/// refusal.
fn from_io(e: &io::Error) -> ActionError {
    from_message(e.to_string())
}

fn from_message(m: String) -> ActionError {
    match m.strip_prefix(FORBIDDEN_PREFIX) {
        Some(rest) => ActionError::Forbidden(rest.trim_start().to_owned()),
        None => ActionError::Failed(m),
    }
}

fn restarting() -> ActionError {
    ActionError::failed("fleetd is restarting")
}

/// Answers `ListActions`: the actions the caller may call, and the
/// terminal-pane actions it may open (the user's only, ADR 0187).
pub(super) async fn list(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    caller: NodeCaller,
) -> response::Kind {
    let loaded = Actions::loaded_async(shared, node).await;
    match &loaded.registry {
        Ok(r) => response::Kind::ActionList(Box::new(ActionList {
            actions: r.list(to_caller(caller)),
            panes: r.list_panes(to_caller(caller)),
        })),
        Err(e) => error(format!("modules unavailable: {e}")),
    }
}

/// Everything a `RunAction` task needs from its connection.
pub(super) struct Start {
    pub(super) node: Arc<Node>,
    pub(super) shared: Arc<Shared>,
    pub(super) caller: NodeCaller,
    pub(super) outbox: mpsc::Sender<Frame>,
    pub(super) conn: u64,
}

/// Starts `req` (request `id`) on a task of its own; it answers on the
/// outbox when done.
pub(super) fn start(s: Start, actions: &ConnActions, id: u64, req: RunAction) {
    let conn_slots = Arc::clone(&actions.slots);
    let cancel = actions.cancel.clone();
    let closed = actions.closed.subscribe();
    tokio::spawn(async move {
        let kind = run(&s, conn_slots, cancel, closed, req, None).await;
        let frame = Frame::Response(Response {
            id,
            kind: Some(kind),
        });
        // A closed connection no longer wants the answer.
        let _ = s.outbox.send(frame).await;
    });
}

/// What pane action `req` runs (ADR 0187), validated as the caller
/// through the registry; nothing is started. `Err` is the error's text.
pub(super) async fn open_pane(
    s: &Start,
    actions: &ConnActions,
    req: RunAction,
) -> Result<PaneCommand, String> {
    // This build to the end, as `RunAction`'s.
    let loaded = Actions::loaded_async(&s.shared, &s.node).await;
    let registry = loaded
        .registry
        .as_ref()
        .map_err(|e| format!("modules unavailable: {e}"))?;
    let call = Call {
        node: Arc::clone(&s.node),
        shared: Arc::clone(&s.shared),
        caller: s.caller,
        loaded: Arc::clone(&loaded),
        cancel: actions.cancel.clone(),
        closed: actions.closed.subscribe(),
        depth: 0,
    };
    registry
        .open_pane(req, actions.cancel.clone(), |w| NodeHost {
            module: w.id.clone(),
            owned_prefix: w.owned_prefix.clone(),
            settings: loaded.settings_of(&w.id),
            role: None,
            storage: NodeStorage {
                node: Arc::clone(&s.node),
                shared: Arc::clone(&s.shared),
                module: w.id.clone(),
            },
            call,
        })
        .await
        .map_err(|e| e.to_string())
}

/// A role spawned through a module (a `worktree = true` role, ADR
/// 0133): the host's spawn adds the role's env and stores its stamp.
#[derive(Clone)]
pub(super) struct RoleSpawn {
    pub(super) stamp: RoleStamp,
    pub(super) env: HashMap<String, String>,
    /// The resolved cwd's folder under its checkout: the agent starts in
    /// the same folder inside the new worktree (when it is there).
    pub(super) subdir: PathBuf,
}

/// The `git-worktree.new-agent` call for a worktree role's built spawn:
/// `slug` and `name` are the agent's name, `repo` its resolved cwd,
/// `command` the built argv, and `labels` the rest of its labels.
pub(super) fn new_agent_request(spawn: &SpawnAgent, base: &str, branch: &str) -> RunAction {
    let name = spawn.labels.get("name").cloned().unwrap_or_default();
    let labels: HashMap<String, String> = spawn
        .labels
        .iter()
        .filter(|(k, _)| k.as_str() != "name")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let command = std::iter::once(spawn.program.clone())
        .chain(spawn.args.iter().cloned())
        .collect();
    let mut params: Vec<(&str, Value)> = vec![
        ("slug", Value::String(name.clone())),
        ("name", Value::String(name)),
        ("repo", Value::String(spawn.cwd.clone())),
        ("command", Value::List(StringList { items: command })),
        ("labels", Value::Map(StringMap { entries: labels })),
    ];
    if !base.is_empty() {
        params.push(("base", Value::String(base.to_owned())));
    }
    if !branch.is_empty() {
        params.push(("branch", Value::String(branch.to_owned())));
    }
    RunAction {
        name: NEW_AGENT_ACTION.into(),
        params: params
            .into_iter()
            .map(|(k, v)| (k.to_owned(), ParamValue { value: Some(v) }))
            .collect(),
        cwd: spawn.cwd.clone(),
    }
}

/// The action a worktree role spawns through.
const NEW_AGENT_ACTION: &str = "git-worktree.new-agent";

/// [`start`] for a worktree role's spawn (request `id`, a `SpawnRole`): it
/// answers `spawned` (or the error) on the outbox, or with `attach` hands
/// the agent to the connection's loop to attach it first.
pub(super) fn start_role(
    s: Start,
    actions: &ConnActions,
    id: u64,
    req: RunAction,
    role: RoleSpawn,
    attach: Option<mpsc::UnboundedSender<(u64, Box<AgentInfo>)>>,
) {
    let conn_slots = Arc::clone(&actions.slots);
    let cancel = actions.cancel.clone();
    let closed = actions.closed.subscribe();
    tokio::spawn(async move {
        let kind = match run(&s, conn_slots, cancel, closed, req, Some(role)).await {
            response::Kind::ActionResult(r) => match r.outcome {
                Some(Outcome::Spawned(sp)) => match (sp.agent, attach) {
                    (Some(agent), Some(back)) => {
                        // The loop answers once attached; if it is gone,
                        // so is the client.
                        let _ = back.send((id, Box::new(agent)));
                        return;
                    }
                    (Some(agent), None) => response::Kind::Spawned(Box::new(agent)),
                    (None, _) => error("the worktree spawn named no agent".into()),
                },
                Some(Outcome::Refused(r)) => error(r.reason),
                Some(Outcome::Done(d)) => error(d.message),
                _ => error("the worktree spawn started no agent".into()),
            },
            other => other,
        };
        let frame = Frame::Response(Response {
            id,
            kind: Some(kind),
        });
        let _ = s.outbox.send(frame).await;
    });
}

async fn run(
    s: &Start,
    conn_slots: Arc<Semaphore>,
    cancel: CancelFlag,
    closed: watch::Receiver<()>,
    req: RunAction,
    role: Option<RoleSpawn>,
) -> response::Kind {
    // This build to the end, whatever replaces it meanwhile.
    let loaded = Actions::loaded_async(&s.shared, &s.node).await;
    if let Err(e) = &loaded.registry {
        return error(format!("modules unavailable: {e}"));
    }
    // Per connection first, so one connection's queue cannot hold daemon
    // slots it is not using.
    let Ok(_conn_slot) = conn_slots.acquire_owned().await else {
        return error("fleetd is stopping".into());
    };
    let Ok(_daemon_slot) = Arc::clone(&s.shared.actions.slots).acquire_owned().await else {
        return error("fleetd is stopping".into());
    };
    let name = req.name.clone();
    info!(conn = s.conn, action = ?name, "action started");
    let call = Call {
        node: Arc::clone(&s.node),
        shared: Arc::clone(&s.shared),
        caller: s.caller,
        loaded: Arc::clone(&loaded),
        cancel,
        closed,
        depth: 0,
    };
    let outcome = run_in(call, req, role).await;
    match outcome {
        Ok(outcome) => {
            info!(conn = s.conn, action = ?name, "action finished");
            response::Kind::ActionResult(Box::new(ActionResult {
                outcome: Some(outcome),
            }))
        }
        Err(e) => {
            info!(conn = s.conn, action = ?name, error = %e, "action failed");
            error(e.to_string())
        }
    }
}

/// How deep `run-action` calls may nest (a module calling its own actions
/// again): each level is a module instance of its own.
const MAX_NESTED: u32 = 8;

/// One action call, and what the calls it makes through `run-action`
/// share with it: the caller, the registry build, the cancel flag and the
/// connection.
#[derive(Clone)]
struct Call {
    node: Arc<Node>,
    shared: Arc<Shared>,
    caller: NodeCaller,
    loaded: Arc<Loaded>,
    cancel: CancelFlag,
    closed: watch::Receiver<()>,
    /// How many `run-action` calls this one is nested in.
    depth: u32,
}

/// Runs `req` as `call`'s caller on `call`'s registry build.
fn run_in(
    call: Call,
    req: RunAction,
    role: Option<RoleSpawn>,
) -> BoxFuture<'static, HostResult<Outcome>> {
    Box::pin(async move {
        let registry = match &call.loaded.registry {
            Ok(r) => r,
            Err(e) => return Err(ActionError::failed(format!("modules unavailable: {e}"))),
        };
        let module = req.name.split('.').next().unwrap_or_default().to_owned();
        let result = registry
            .run(req, call.cancel.clone(), |w| NodeHost {
                module: w.id.clone(),
                owned_prefix: w.owned_prefix.clone(),
                settings: call.loaded.settings_of(&w.id),
                role,
                storage: NodeStorage {
                    node: Arc::clone(&call.node),
                    shared: Arc::clone(&call.shared),
                    module: w.id.clone(),
                },
                call: call.clone(),
            })
            .await;
        if let Err(ActionError::Fault(_)) = &result
            && let Some(why) = call.shared.actions.faults.announce(&module)
        {
            // Off the call's path: it answers now, and the next call is
            // refused already (the registry asks `faults`).
            let (node, shared) = (Arc::clone(&call.node), Arc::clone(&call.shared));
            tokio::spawn(async move {
                super::module::auto_disable(&node, &shared, module, why).await;
            });
        }
        result
    })
}

/// Runs `f` on the blocking pool; a node error becomes the module's.
async fn blocking<T: Send + 'static>(
    node: &Arc<Node>,
    f: impl FnOnce(&Node) -> io::Result<T> + Send + 'static,
) -> HostResult<T> {
    let node = Arc::clone(node);
    match tokio::task::spawn_blocking(move || f(&node)).await {
        Ok(r) => r.map_err(|e| from_io(&e)),
        Err(e) => Err(ActionError::failed(e.to_string())),
    }
}

/// [`blocking`], admitted as a request that changes the node (refused
/// while fleetd is restarting, and holding a restart off while it runs).
async fn admitted<T: Send + 'static>(
    shared: &Arc<Shared>,
    node: &Arc<Node>,
    f: impl FnOnce(&Node) -> io::Result<T> + Send + 'static,
) -> HostResult<T> {
    let Some(_admitted) = shared.admit() else {
        return Err(restarting());
    };
    blocking(node, f).await
}

/// The host a module's event handler gets (ADR 0185): the node, acting
/// as the user, with the module's settings of `loaded`. Dropping `closed`'s
/// sender withdraws a spawn it has waiting for approval.
pub(super) fn event_host(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    loaded: &Arc<Loaded>,
    module: &fleet_module::ModuleInfo,
    closed: watch::Receiver<()>,
) -> impl Host + use<> {
    NodeHost {
        call: Call {
            node: Arc::clone(node),
            shared: Arc::clone(shared),
            caller: NodeCaller::User,
            loaded: Arc::clone(loaded),
            cancel: CancelFlag::default(),
            closed,
            depth: 0,
        },
        module: module.id.clone(),
        owned_prefix: module.owned_prefix.clone(),
        settings: loaded.settings_of(&module.id),
        role: None,
        storage: NodeStorage {
            node: Arc::clone(node),
            shared: Arc::clone(shared),
            module: module.id.clone(),
        },
    }
}

/// The node, as one module's host for one call of `caller`'s.
struct NodeHost {
    /// The call this host serves (its caller, node and connection), and
    /// what the calls it makes through `run-action` share.
    call: Call,
    /// The module's id.
    module: String,
    owned_prefix: Option<String>,
    /// The module's settings, as read for the registry's build.
    settings: Result<Params, String>,
    /// A role spawned through the module (ADR 0133).
    role: Option<RoleSpawn>,
    storage: NodeStorage,
}

fn to_exec(req: ExecRequest) -> primitives::ExecRequest {
    primitives::ExecRequest {
        argv: req.argv,
        cwd: PathBuf::from(req.cwd),
        env: req.env.into_iter().collect(),
        clear_env: req.clear_env,
        stdin: req.stdin.unwrap_or_default(),
        timeout: Duration::from_millis(req.timeout_ms),
        max_output: usize::try_from(req.max_output).unwrap_or(usize::MAX),
    }
}

fn from_exec(r: primitives::ExecResult) -> ExecOutput {
    ExecOutput {
        // A signal or the timeout ended it: no exit code.
        exit_code: (r.signal == 0 && !r.timed_out).then_some(r.exit_code),
        stdout: r.stdout,
        stderr: r.stderr,
        timed_out: r.timed_out,
        stdout_truncated: r.stdout_truncated,
        stderr_truncated: r.stderr_truncated,
    }
}

fn from_listing(l: primitives::DirListing) -> DirListing {
    DirListing {
        entries: l
            .entries
            .into_iter()
            .map(|e| DirEntry {
                name: e.name,
                kind: match e.kind {
                    primitives::EntryKind::File => EntryKind::File,
                    primitives::EntryKind::Dir => EntryKind::Dir,
                    primitives::EntryKind::Symlink => EntryKind::Symlink,
                    primitives::EntryKind::Other => EntryKind::Other,
                },
                size: e.size,
                mtime_unix_ms: e.mtime_unix_ms,
            })
            .collect(),
        truncated: l.truncated,
    }
}

impl NodeHost {
    /// Waits for the user's approval of an agent's spawn (ADR 0079), as a
    /// `Spawn` request does: the quotas and labels are checked first, then
    /// the request waits, and is withdrawn if the connection closes.
    async fn approve(&self, a: u64, req: &SpawnAgent, timeout_secs: u32) -> HostResult<()> {
        let caller = self.call.caller;
        let spawn = req.clone();
        let owned = self.owned_prefix.clone();
        let role = self.role.as_ref().map(|r| {
            (
                r.stamp.role.clone(),
                r.stamp.snapshot.model.clone(),
                fleet_node::roles::ends_on_done(&r.stamp.snapshot),
            )
        });
        let mut pending = blocking(&self.call.node, move |n| match &owned {
            Some(prefix) => n.precheck_spawn_for_module(caller, &spawn, prefix),
            None => n.precheck_spawn(caller, &spawn),
        })
        .await?;
        if let Some((role, model, ends_on_done)) = role {
            pending.labels.insert(ROLE_LABEL.into(), role.clone());
            pending.role = role;
            pending.model = model;
            pending.ends_on_done = ends_on_done;
        }
        let approvals = self.call.node.approvals();
        if approvals.list().iter().filter(|p| p.parent == a).count() >= MAX_PENDING_PER_AGENT {
            return Err(from_io(&forbidden(format!(
                "{MAX_PENDING_PER_AGENT} spawns of agent {a} already wait for approval"
            ))));
        }
        let now = now_ms();
        pending.asked_unix_ms = now;
        pending.expires_unix_ms = now.saturating_add(i64::from(timeout_secs) * 1000);
        let mut ticket = approvals.ask(pending);
        info!(
            agent = a,
            pending = ticket.id(),
            "an action's spawn waits for approval"
        );
        let mut closed = self.call.closed.clone();
        let wait = Duration::from_secs(u64::from(timeout_secs));
        let decided = tokio::select! {
            r = tokio::time::timeout(wait, ticket.decision()) => r.ok(),
            _ = closed.changed() => {
                // Dropping the ticket withdraws the request.
                drop(ticket);
                return Err(ActionError::Cancelled);
            }
        };
        let decision = match decided {
            Some(d) => d,
            None => ticket.expire(),
        };
        match node_approval::refusal(decision, timeout_secs) {
            None => Ok(()),
            Some(message) => Err(from_message(message)),
        }
    }
}

impl Host for NodeHost {
    fn caller(&self) -> Caller {
        to_caller(self.call.caller)
    }

    fn exec(&self, req: ExecRequest) -> BoxFuture<'_, HostResult<ExecOutput>> {
        // The node's own Exec (ADR 0091): its concurrency limit, process
        // group and timeout; dropping the future (the action's task ends)
        // kills the child.
        let env = self.call.node.login_env();
        Box::pin(async move {
            primitives::exec(to_exec(req), env)
                .await
                .map(from_exec)
                .map_err(|e| from_io(&e))
        })
    }

    fn read_file(&self, req: ReadFileRequest) -> BoxFuture<'_, HostResult<FileData>> {
        Box::pin(blocking(&self.call.node, move |_| {
            let d = primitives::read_file(&primitives::ReadFileRequest {
                path: PathBuf::from(req.path),
                offset: req.offset,
                max_bytes: usize::try_from(req.max_bytes).unwrap_or(usize::MAX),
            })?;
            Ok(FileData {
                data: d.data,
                size: d.size,
                mtime_unix_ms: d.mtime_unix_ms,
                eof: d.eof,
            })
        }))
    }

    fn list_dir(&self, req: ListDirRequest) -> BoxFuture<'_, HostResult<DirListing>> {
        Box::pin(blocking(&self.call.node, move |_| {
            primitives::list_dir(&primitives::ListDirRequest {
                path: PathBuf::from(req.path),
                max_entries: req.max_entries as usize,
            })
            .map(from_listing)
        }))
    }

    fn spawn(&self, mut req: SpawnAgent) -> BoxFuture<'_, HostResult<AgentInfo>> {
        Box::pin(async move {
            if let Some(role) = &self.role {
                req.env.extend(role.env.clone());
                let inside = Path::new(&req.cwd).join(&role.subdir);
                if !role.subdir.as_os_str().is_empty() && inside.is_dir() {
                    req.cwd = inside.to_string_lossy().into_owned();
                }
            }
            if let (NodeCaller::Agent(a), Some(timeout)) =
                (self.call.caller, self.call.node.spawn_approval())
            {
                self.approve(a, &req, timeout).await?;
            }
            let caller = self.call.caller;
            let owned = self.owned_prefix.clone();
            let stamp = self.role.as_ref().map(|r| r.stamp.clone());
            let shared = Arc::clone(&self.call.shared);
            let info = admitted(&self.call.shared, &self.call.node, move |n| {
                // The user's spawn, in the folder it starts in (a new
                // worktree): the modules' spawn hooks (ADR 0144).
                super::stamp::stamp(&shared, n, caller, &mut req);
                match (&owned, &stamp) {
                    (Some(prefix), Some(stamp)) => {
                        n.spawn_role_for_module(caller, req, prefix, stamp)
                    }
                    (Some(prefix), None) => n.spawn_for_module(caller, req, prefix),
                    (None, Some(stamp)) => n.spawn_role_by(caller, req, stamp),
                    (None, None) => n.spawn_by(caller, req),
                }
            })
            .await?;
            info!(agent = info.id, "spawned by an action");
            Ok(info)
        })
    }

    fn check_spawn(&self) -> BoxFuture<'_, HostResult<()>> {
        let caller = self.call.caller;
        Box::pin(blocking(&self.call.node, move |n| n.check_spawn(caller)))
    }

    fn list_agents(&self, selector: Labels) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        let caller = self.call.caller;
        Box::pin(blocking(&self.call.node, move |n| {
            n.list_for(caller, &selector)
        }))
    }

    fn running_agents(&self) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        // Unscoped on purpose (safety checks only), so stripped to what
        // such a check needs: the `name` and the module's own labels.
        let owned = self.owned_prefix.clone();
        Box::pin(blocking(&self.call.node, move |n| {
            Ok(n.list()?
                .into_iter()
                .filter(|a| a.state() == AgentState::Running)
                .map(|a| AgentInfo {
                    id: a.id,
                    state: a.state,
                    cwd: a.cwd,
                    labels: a
                        .labels
                        .into_iter()
                        .filter(|(k, _)| {
                            k == "name" || owned.as_deref().is_some_and(|p| k.starts_with(p))
                        })
                        .collect(),
                    ..Default::default()
                })
                .collect())
        }))
    }

    fn set_labels(
        &self,
        agent: u64,
        set: Labels,
        remove: Vec<String>,
    ) -> BoxFuture<'_, HostResult<()>> {
        let caller = self.call.caller;
        Box::pin(admitted(&self.call.shared, &self.call.node, move |n| {
            if let NodeCaller::Agent(a) = caller {
                let reach = n.reach(a)?;
                if !n.tree()?.reaches(a, &reach, agent) {
                    return Err(forbidden(match reach {
                        Reach::Fleet | Reach::Project(_) => {
                            format!("agent {agent} is not in agent {a}'s reach")
                        }
                        Reach::Descendants => {
                            format!("agent {agent} is not a descendant of agent {a}")
                        }
                    }));
                }
            }
            n.set_labels(agent, set, &remove)
        }))
    }

    fn forget(&self, ids: Vec<u64>) -> BoxFuture<'_, HostResult<Forgotten>> {
        let caller = self.call.caller;
        Box::pin(admitted(&self.call.shared, &self.call.node, move |n| {
            n.forget_by(caller, &ids, false, &Labels::new(), None)
                .map(|o| Forgotten {
                    ids: o.forgotten,
                    refused: o.refused,
                })
                .map_err(|e| e.error)
        }))
    }

    fn settings(&self) -> BoxFuture<'_, HostResult<Params>> {
        // Read when the registry was built; a save of `config.toml`
        // replaces the build (see `Actions`).
        let settings = self.settings.clone().map_err(ActionError::Failed);
        Box::pin(std::future::ready(settings))
    }

    fn storage(&self) -> &dyn Storage {
        &self.storage
    }

    /// A notification is a message to the user's mailbox, from the caller,
    /// naming the module (ADR 0189).
    fn notify(&self, title: String, body: String) -> BoxFuture<'_, HostResult<()>> {
        let caller = self.call.caller;
        let text = if body.is_empty() {
            format!("[{}] {title}", self.module)
        } else {
            format!("[{}] {title}\n{body}", self.module)
        };
        Box::pin(admitted(&self.call.shared, &self.call.node, move |n| {
            let req = fleet_proto::SendMessage {
                body: text,
                to_user: true,
                ..Default::default()
            };
            n.send_message(caller, &req).map(|_| ())
        }))
    }

    /// `fleet message <agent>` as the caller: the node holds it to the
    /// caller's scope (and `Checked` to what `list_agents` shows).
    fn message(&self, agent: u64, text: String) -> BoxFuture<'_, HostResult<()>> {
        let caller = self.call.caller;
        Box::pin(admitted(&self.call.shared, &self.call.node, move |n| {
            let req = fleet_proto::SendMessage {
                body: text,
                agent_ids: vec![agent],
                ..Default::default()
            };
            n.send_message(caller, &req).map(|_| ())
        }))
    }

    /// Another action, as the caller, on this call's registry build and
    /// cancel flag; it takes no slot of its own (its caller holds one).
    fn run_action(&self, req: RunAction) -> BoxFuture<'_, HostResult<Outcome>> {
        if self.call.depth >= MAX_NESTED {
            let e = ActionError::failed(format!(
                "{}: run-action nested more than {MAX_NESTED} deep",
                req.name
            ));
            return Box::pin(std::future::ready(Err(e)));
        }
        let mut call = self.call.clone();
        call.depth += 1;
        info!(action = ?req.name, depth = call.depth, "action called by a module");
        Box::pin(async move {
            // The fault is the called module's (counted for it): to the
            // caller it is a failure.
            run_in(call, req, None).await.map_err(|e| match e {
                ActionError::Fault(m) => ActionError::Failed(m),
                e => e,
            })
        })
    }
}

/// A module's storage in the node's `module_kv` table.
struct NodeStorage {
    node: Arc<Node>,
    shared: Arc<Shared>,
    module: String,
}

impl Storage for NodeStorage {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        let (w, k) = (self.module.clone(), key.to_owned());
        Box::pin(blocking(&self.node, move |n| n.kv_get(&w, &k)))
    }
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        let (w, k) = (self.module.clone(), key.to_owned());
        Box::pin(admitted(&self.shared, &self.node, move |n| {
            n.kv_put(&w, &k, &value)
        }))
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        let (w, k) = (self.module.clone(), key.to_owned());
        Box::pin(admitted(&self.shared, &self.node, move |n| {
            n.kv_delete(&w, &k)
        }))
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        let (w, p) = (self.module.clone(), prefix.to_owned());
        Box::pin(blocking(&self.node, move |n| n.kv_keys(&w, &p)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fleet_module::{ActionCall, ActionOutcome, Manifest};
    use fleet_node::scope::{PARENT_LABEL, Quotas};
    use fleet_proto::action_result::Outcome;
    use fleet_proto::param_value::Value;
    use fleet_proto::{
        ActionCallers, ActionDone, ActionSpawned, ActionSpec, ListActions, ParamKind, Request,
        StringMap, request,
    };

    use super::*;
    use crate::scope::Scope;
    use crate::server::Connection;
    use crate::server::tests::{next_response, test_server_conn, test_server_conn_in};

    /// A module for tests (id `t`, owning `t.`): its actions say what
    /// they got and what the host did.
    struct TestFlow {
        /// `block` waits for a permit here.
        gate: Arc<Semaphore>,
        running: AtomicUsize,
        most_running: AtomicUsize,
        /// What `block`'s host call after the gate returned.
        after_gate: Mutex<Vec<String>>,
        /// The module's `fs:read:` prefix.
        read_root: String,
        /// How many `nest` calls ran.
        nested: AtomicUsize,
    }

    impl Default for TestFlow {
        fn default() -> Self {
            TestFlow {
                gate: Arc::new(Semaphore::new(0)),
                running: AtomicUsize::new(0),
                most_running: AtomicUsize::new(0),
                after_gate: Mutex::new(Vec::new()),
                read_root: "/nowhere".into(),
                nested: AtomicUsize::new(0),
            }
        }
    }

    fn spec(name: &str, callers: ActionCallers, params: &[(&str, ParamKind)]) -> ActionSpec {
        ActionSpec {
            name: format!("t.{name}"),
            callers: callers as i32,
            params: params
                .iter()
                .map(|(k, kind)| ParamSpec {
                    key: (*k).into(),
                    kind: *kind as i32,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn done(message: String) -> ActionOutcome {
        Outcome::Done(ActionDone { message })
    }

    impl Module for TestFlow {
        fn id(&self) -> &str {
            "t"
        }
        fn manifest(&self) -> Result<Manifest, String> {
            let read = format!("fs:read:{}", self.read_root);
            Manifest::parse(&[
                "exec:git",
                "exec:sh",
                "spawn",
                "labels:t.",
                "storage:own",
                "action:t.nest",
                &read,
            ])
        }
        fn actions(&self) -> Vec<ActionSpec> {
            use ActionCallers::{User, UserAndAgents as Both};
            vec![
                spec("echo", Both, &[("agent", ParamKind::ParamAgent)]),
                spec("label", Both, &[("agent", ParamKind::ParamAgent)]),
                spec("running", Both, &[]),
                spec("mine", User, &[]),
                spec("spawn", Both, &[("labels", ParamKind::ParamLabels)]),
                spec("block", Both, &[]),
                spec("store", Both, &[]),
                spec("settings", Both, &[]),
                spec("exec", Both, &[("argv", ParamKind::ParamArgv)]),
                spec("read", Both, &[("path", ParamKind::ParamPath)]),
                spec("ls", Both, &[("path", ParamKind::ParamPath)]),
                spec("nest", Both, &[]),
            ]
        }
        fn settings(&self) -> Vec<ParamSpec> {
            vec![ParamSpec {
                key: "limit".into(),
                kind: ParamKind::ParamInt as i32,
                default: Some(ParamValue {
                    value: Some(Value::Int(5)),
                }),
                ..Default::default()
            }]
        }
        fn run<'a>(
            &'a self,
            host: &'a dyn Host,
            call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async move {
                match call.action.as_str() {
                    // Calls itself through `run-action`, for ever.
                    "nest" => {
                        self.nested.fetch_add(1, Ordering::SeqCst);
                        let req = RunAction {
                            name: "t.nest".into(),
                            ..Default::default()
                        };
                        host.run_action(req).await
                    }
                    "settings" => Ok(done(format!("{:?}", host.settings().await?.int("limit")))),
                    "echo" | "mine" => Ok(done(format!(
                        "{:?} {:?} {}",
                        host.caller(),
                        call.params.agent("agent"),
                        call.cwd
                    ))),
                    "running" => {
                        let mut all = host.running_agents().await?;
                        all.sort_by_key(|a| a.id);
                        let rows: Vec<String> = all
                            .iter()
                            .map(|a| {
                                let mut keys: Vec<&String> = a.labels.keys().collect();
                                keys.sort();
                                format!("{}:{keys:?}", a.id)
                            })
                            .collect();
                        Ok(done(rows.join(" ")))
                    }
                    "label" => {
                        let agent = call.params.agent("agent").unwrap_or_default();
                        let set = [("t.seen".to_string(), "yes".to_string())].into();
                        host.set_labels(agent, set, vec![]).await?;
                        Ok(done(format!("labelled {agent}")))
                    }
                    "spawn" => {
                        let mut labels = call.params.map("labels").cloned().unwrap_or_default();
                        labels.insert("t.where".into(), "/wt/new".into());
                        let agent = host
                            .spawn(SpawnAgent {
                                program: "/bin/sh".into(),
                                args: vec!["-c".into(), "exec sleep 600".into()],
                                labels,
                                ..Default::default()
                            })
                            .await?;
                        Ok(Outcome::Spawned(Box::new(ActionSpawned {
                            agent: Some(agent),
                            message: "started".into(),
                        })))
                    }
                    "block" => {
                        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                        self.most_running.fetch_max(now, Ordering::SeqCst);
                        let permit = self.gate.acquire().await;
                        permit.unwrap().forget();
                        self.running.fetch_sub(1, Ordering::SeqCst);
                        let got = host.storage().get("k").await;
                        self.after_gate.lock().unwrap().push(format!("{got:?}"));
                        got.map(|_| done("unblocked".into()))
                    }
                    "store" => {
                        host.storage().put("k", b"v".to_vec()).await?;
                        let v = host.storage().get("k").await?.unwrap_or_default();
                        Ok(done(String::from_utf8_lossy(&v).into_owned()))
                    }
                    "exec" => {
                        let out = host
                            .exec(ExecRequest {
                                argv: call.params.list("argv").unwrap_or_default().to_vec(),
                                cwd: "/".into(),
                                env: [("T_VAR".to_string(), "set".to_string())].into(),
                                timeout_ms: 5_000,
                                ..Default::default()
                            })
                            .await?;
                        Ok(done(format!(
                            "{:?} {:?} {:?} {}",
                            out.exit_code,
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr),
                            out.timed_out
                        )))
                    }
                    "read" => {
                        let d = host
                            .read_file(ReadFileRequest {
                                path: call.params.string("path").unwrap_or_default().into(),
                                offset: 1,
                                max_bytes: 3,
                            })
                            .await?;
                        Ok(done(format!(
                            "{} {} {}",
                            String::from_utf8_lossy(&d.data),
                            d.size,
                            d.eof
                        )))
                    }
                    "ls" => {
                        let l = host
                            .list_dir(ListDirRequest {
                                path: call.params.string("path").unwrap_or_default().into(),
                                max_entries: 0,
                            })
                            .await?;
                        let mut names: Vec<String> = l
                            .entries
                            .iter()
                            .map(|e| format!("{}:{:?}", e.name, e.kind))
                            .collect();
                        names.sort();
                        Ok(done(names.join(" ")))
                    }
                    other => Err(ActionError::invalid(format!("no {other}"))),
                }
            })
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        node: Arc<Node>,
        flow: Arc<TestFlow>,
        conn: Connection,
        rx: mpsc::Receiver<Frame>,
        _server: super::super::Server,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.node.shutdown();
        }
    }

    /// A user's connection to a node with the test module.
    fn fixture(quotas: Quotas) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap().with_quotas(quotas));
        let (server, conn, rx) = test_server_conn_in(Arc::clone(&node), dir.path());
        let flow = Arc::new(TestFlow::default());
        server.shared.actions.preset(vec![flow.clone()]);
        Fixture {
            _dir: dir,
            node,
            flow,
            conn,
            rx,
            _server: server,
        }
    }

    fn as_agent(f: &mut Fixture, a: u64) {
        f.conn.caller = NodeCaller::Agent(a);
        f.conn.scope = Scope::new(&f.node, f.conn.caller, f.node.reach(a).unwrap());
    }

    fn sleeper(labels: &[(&str, &str)]) -> SpawnAgent {
        SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            ..Default::default()
        }
    }

    fn run_req(name: &str, params: Vec<(&str, Value)>) -> request::Kind {
        request::Kind::RunAction(Box::new(RunAction {
            name: name.into(),
            params: params
                .into_iter()
                .map(|(k, v)| (k.to_string(), ParamValue { value: Some(v) }))
                .collect(),
            cwd: "/here".into(),
        }))
    }

    async fn call(f: &mut Fixture, id: u64, kind: request::Kind) -> response::Kind {
        assert!(
            f.conn
                .handle(Request {
                    id,
                    kind: Some(kind)
                })
                .await
        );
        let r = next_response(&mut f.rx).await;
        assert_eq!(r.id, id);
        r.kind.unwrap()
    }

    fn outcome(kind: response::Kind) -> Outcome {
        match kind {
            response::Kind::ActionResult(r) => r.outcome.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn error_text(kind: response::Kind) -> String {
        match kind {
            response::Kind::Error(e) => e.message,
            other => panic!("{other:?}"),
        }
    }

    async fn wait_until(mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn names(kind: response::Kind) -> Vec<String> {
        match kind {
            response::Kind::ActionList(l) => l.actions.into_iter().map(|a| a.name).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn agents_list_only_the_actions_open_to_them() {
        let mut f = fixture(Quotas::default());
        let all = names(call(&mut f, 1, request::Kind::ListActions(ListActions {})).await);
        assert!(all.contains(&"t.mine".to_string()), "{all:?}");
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        as_agent(&mut f, a);
        let theirs = names(call(&mut f, 2, request::Kind::ListActions(ListActions {})).await);
        assert_eq!(theirs.len(), all.len() - 1);
        assert!(!theirs.contains(&"t.mine".to_string()));
    }

    #[tokio::test]
    async fn a_module_reads_its_own_settings_from_config_toml_after_each_save() {
        let mut f = fixture(Quotas::default());
        let config = f._dir.path().join("config.toml");
        let mut read = async |id| call(&mut f, id, run_req("t.settings", vec![])).await;
        let message = |kind| match outcome(kind) {
            Outcome::Done(d) => d.message,
            other => panic!("{other:?}"),
        };
        assert_eq!(message(read(1).await), "Some(5)", "no file: the default");
        // `off` is not an enabled module: its table is never checked.
        std::fs::write(&config, "[modules.off]\nx = 1\n[modules.t]\nlimit = 9\n").unwrap();
        assert_eq!(message(read(2).await), "Some(9)");
        std::fs::write(&config, "[modules.t]\nlimit = \"no\"\n").unwrap();
        let e = error_text(read(3).await);
        assert!(e.contains("[modules.t] limit"), "{e}");
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        let e = error_text(read(4).await);
        assert!(e.contains("config.toml"), "{e}");
    }

    #[tokio::test]
    async fn the_built_in_registry_is_well_formed() {
        assert!(Registry::new(builtin_modules(Path::new("/nonexistent/config.toml"))).is_ok());
    }

    #[test]
    fn the_registry_starts_with_the_built_ins_fleet_module_ls_lists() {
        let modules = builtin_modules(Path::new("/nonexistent/config.toml"));
        let ids: Vec<&str> = modules.iter().map(|m| m.id()).collect();
        let listed: Vec<&str> = fleet_module::builtin::packages()
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(ids, listed);
    }

    #[tokio::test]
    async fn the_git_worktree_module_is_built_in() {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let (_server, mut conn, mut rx) = test_server_conn(Arc::clone(&node));
        assert!(
            conn.handle(Request {
                id: 1,
                kind: Some(request::Kind::ListActions(ListActions {}))
            })
            .await
        );
        let all = names(next_response(&mut rx).await.kind.unwrap());
        for a in ["new-agent", "diff", "archive", "ls", "prune"] {
            assert!(all.contains(&format!("git-worktree.{a}")), "{all:?}");
        }
        node.shutdown();
    }

    #[tokio::test]
    async fn a_fleet_agent_names_any_agent_in_git_worktree_but_not_force_or_prune() {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let o = node.spawn(sleeper(&[])).unwrap().id;
        node.set_reach_for_test(o, Reach::Fleet);
        let other = node
            .spawn(SpawnAgent {
                cwd: dir.path().display().to_string(),
                ..sleeper(&[])
            })
            .unwrap()
            .id;
        let (_server, mut conn, mut rx) = test_server_conn(Arc::clone(&node));
        conn.caller = NodeCaller::Agent(o);
        conn.scope = Scope::new(&node, conn.caller, node.reach(o).unwrap());
        let mut run = async |id, name: &str, params: Vec<(&str, Value)>| {
            assert!(
                conn.handle(Request {
                    id,
                    kind: Some(run_req(name, params)),
                })
                .await
            );
            next_response(&mut rx).await.kind.unwrap()
        };
        let agent = || ("agent", Value::Int(other as i64));
        // Its `agent` param passes the scope check: what fails is the
        // checkout (the agent's cwd is no git worktree), not the reach.
        let e = error_text(run(1, "git-worktree.diff", vec![agent()]).await);
        assert!(!e.starts_with("forbidden:"), "{e}");
        let e = error_text(
            run(
                2,
                "git-worktree.archive",
                vec![agent(), ("force", Value::Bool(true))],
            )
            .await,
        );
        assert!(e.starts_with("forbidden:"), "{e}");
        let e = error_text(run(3, "git-worktree.prune", vec![]).await);
        assert!(e.starts_with("forbidden:"), "{e}");
        // The same diff from a Descendants agent is refused by scope.
        drop(run);
        let plain = node.spawn(sleeper(&[])).unwrap().id;
        conn.caller = NodeCaller::Agent(plain);
        conn.scope = Scope::new(&node, conn.caller, node.reach(plain).unwrap());
        assert!(
            conn.handle(Request {
                id: 4,
                kind: Some(run_req("git-worktree.diff", vec![agent()])),
            })
            .await
        );
        let e = error_text(next_response(&mut rx).await.kind.unwrap());
        assert!(e.starts_with("forbidden:"), "{e}");
        node.shutdown();
    }

    #[tokio::test]
    async fn an_action_runs_as_its_caller_with_its_cwd() {
        let mut f = fixture(Quotas::default());
        let kid = f.node.spawn(sleeper(&[("name", "kid")])).unwrap().id;
        let got = outcome(
            call(
                &mut f,
                1,
                run_req("t.echo", vec![("agent", Value::String("kid".into()))]),
            )
            .await,
        );
        assert_eq!(got, done(format!("User Some({kid}) /here")));
        let e = error_text(call(&mut f, 2, run_req("t.nope", vec![])).await);
        assert!(e.contains("no action"), "{e}");
    }

    #[tokio::test]
    async fn an_agent_is_held_to_its_scope() {
        let mut f = fixture(Quotas::default());
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        let other = f.node.spawn(sleeper(&[])).unwrap().id;
        let kid = f
            .node
            .spawn_by(NodeCaller::Agent(a), sleeper(&[]))
            .unwrap()
            .id;
        as_agent(&mut f, a);
        let got = outcome(
            call(
                &mut f,
                1,
                run_req("t.echo", vec![("agent", Value::Int(kid as i64))]),
            )
            .await,
        );
        assert_eq!(got, done(format!("Agent({a}) Some({kid}) /here")));
        let e = error_text(
            call(
                &mut f,
                2,
                run_req("t.echo", vec![("agent", Value::Int(other as i64))]),
            )
            .await,
        );
        assert!(e.starts_with("forbidden:"), "{e}");
        let e = error_text(call(&mut f, 3, run_req("t.mine", vec![])).await);
        assert!(e.starts_with("forbidden:"), "{e}");
    }

    #[tokio::test]
    async fn a_fleet_agents_agent_params_reach_every_agent_but_itself_and_root_shells() {
        let mut f = fixture(Quotas::default());
        let o = f.node.spawn(sleeper(&[])).unwrap().id;
        f.node.set_reach_for_test(o, Reach::Fleet);
        let other = f.node.spawn(sleeper(&[])).unwrap().id;
        let shell = f.node.spawn(sleeper(&[("kind", "shell")])).unwrap().id;
        as_agent(&mut f, o);
        // An `agent` param names a non-descendant: `list_for` widened it.
        let got = outcome(
            call(
                &mut f,
                1,
                run_req("t.echo", vec![("agent", Value::Int(other as i64))]),
            )
            .await,
        );
        assert_eq!(got, done(format!("Agent({o}) Some({other}) /here")));
        // The module labels it, in its own prefix only.
        let got = outcome(
            call(
                &mut f,
                2,
                run_req("t.label", vec![("agent", Value::Int(other as i64))]),
            )
            .await,
        );
        assert_eq!(got, done(format!("labelled {other}")));
        let info = f.node.list().unwrap().into_iter().find(|a| a.id == other);
        let seen = info.unwrap().labels.get("t.seen").cloned();
        assert_eq!(seen.as_deref(), Some("yes"));
        // Not the user's root shell, and not itself.
        for (id, target) in [(3, shell), (4, o)] {
            for action in ["t.echo", "t.label"] {
                let e = error_text(
                    call(
                        &mut f,
                        id,
                        run_req(action, vec![("agent", Value::Int(target as i64))]),
                    )
                    .await,
                );
                assert!(e.starts_with("forbidden:"), "{action} {target}: {e}");
            }
        }
    }

    #[tokio::test]
    async fn running_agents_is_every_running_agent_with_only_name_and_owned_labels() {
        // The archive safety check's view (ADR 0134): whatever the caller's
        // scope, the user's root shell included, exited agents not.
        let mut f = fixture(Quotas::default());
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        let shell = f
            .node
            .spawn(sleeper(&[
                ("kind", "shell"),
                ("name", "term"),
                ("t.x", "1"),
            ]))
            .unwrap()
            .id;
        let gone = f
            .node
            .spawn(SpawnAgent {
                args: vec!["-c".into(), "exit 0".into()],
                ..sleeper(&[])
            })
            .unwrap()
            .id;
        wait_until(|| f.node.exit_code(gone).is_some()).await;
        as_agent(&mut f, a);
        let got = outcome(call(&mut f, 1, run_req("t.running", vec![])).await);
        assert_eq!(got, done(format!("{a}:[] {shell}:[\"name\", \"t.x\"]")));
    }

    #[tokio::test]
    async fn an_agents_action_spawns_its_child_with_the_modules_labels() {
        let mut f = fixture(Quotas::default());
        let a = f
            .node
            .spawn(sleeper(&[("project", "p"), ("t.where", "/wt/parent")]))
            .unwrap()
            .id;
        as_agent(&mut f, a);
        let labels = Value::Map(StringMap {
            entries: HashMap::from([("role".to_string(), "rev".to_string())]),
        });
        let Outcome::Spawned(s) =
            outcome(call(&mut f, 1, run_req("t.spawn", vec![("labels", labels)])).await)
        else {
            panic!("not spawned");
        };
        let child = s.agent.unwrap();
        assert_eq!(child.labels.get(PARENT_LABEL), Some(&a.to_string()));
        assert_eq!(child.labels.get("project").map(String::as_str), Some("p"));
        assert_eq!(child.labels.get("role").map(String::as_str), Some("rev"));
        assert_eq!(
            child.labels.get("t.where").map(String::as_str),
            Some("/wt/new"),
            "the module's own key replaced the inherited one"
        );
        // The agent cannot put the module's prefix in its own labels.
        let sneaky = Value::Map(StringMap {
            entries: HashMap::from([("t.where".to_string(), "/etc".to_string())]),
        });
        let e = error_text(call(&mut f, 2, run_req("t.spawn", vec![("labels", sneaky)])).await);
        assert!(e.starts_with("forbidden:"), "{e}");
    }

    #[tokio::test]
    async fn an_agents_action_spawn_is_under_its_quota() {
        let mut f = fixture(Quotas {
            max_children: 0,
            ..Quotas::default()
        });
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        as_agent(&mut f, a);
        let e = error_text(call(&mut f, 1, run_req("t.spawn", vec![])).await);
        assert!(
            e.starts_with("forbidden:") && e.contains("max_children"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn an_agents_action_spawn_waits_for_approval() {
        let mut f = fixture(Quotas {
            spawn_approval: true,
            spawn_approval_timeout_secs: 60,
            ..Quotas::default()
        });
        let a = f
            .node
            .spawn(sleeper(&[("t.where", "/wt/parent")]))
            .unwrap()
            .id;
        as_agent(&mut f, a);
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(run_req("t.spawn", vec![]))
                })
                .await
        );
        let node = Arc::clone(&f.node);
        wait_until(|| !node.approvals().list().is_empty()).await;
        let pending = f.node.approvals().list().remove(0);
        assert_eq!(pending.parent, a);
        assert_eq!(
            pending.labels.get("t.where").map(String::as_str),
            Some("/wt/new")
        );
        f.node.approvals().decide(pending.id, false).unwrap();
        let e = error_text(next_response(&mut f.rx).await.kind.unwrap());
        assert!(
            e.starts_with("forbidden:") && e.contains("not approved"),
            "{e}"
        );

        assert!(
            f.conn
                .handle(Request {
                    id: 2,
                    kind: Some(run_req("t.spawn", vec![]))
                })
                .await
        );
        wait_until(|| !node.approvals().list().is_empty()).await;
        let pending = f.node.approvals().list().remove(0);
        f.node.approvals().decide(pending.id, true).unwrap();
        assert!(matches!(
            outcome(next_response(&mut f.rx).await.kind.unwrap()),
            Outcome::Spawned(_)
        ));
    }

    #[tokio::test]
    async fn closing_the_connection_withdraws_an_actions_pending_spawn() {
        let mut f = fixture(Quotas {
            spawn_approval: true,
            spawn_approval_timeout_secs: 60,
            ..Quotas::default()
        });
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        as_agent(&mut f, a);
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(run_req("t.spawn", vec![]))
                })
                .await
        );
        let node = Arc::clone(&f.node);
        wait_until(|| !node.approvals().list().is_empty()).await;
        f.conn.actions = ConnActions::new();
        wait_until(|| node.approvals().list().is_empty()).await;
        assert_eq!(f.node.list().unwrap().len(), 1, "nothing was spawned");
    }

    #[tokio::test]
    async fn a_connection_runs_four_actions_at_once_and_queues_the_rest() {
        let mut f = fixture(Quotas::default());
        for id in 0..6 {
            assert!(
                f.conn
                    .handle(Request {
                        id,
                        kind: Some(run_req("t.block", vec![]))
                    })
                    .await
            );
        }
        let flow = Arc::clone(&f.flow);
        wait_until(|| flow.running.load(Ordering::SeqCst) == MAX_PER_CONNECTION).await;
        // The connection still answers other requests meanwhile.
        names(call(&mut f, 50, request::Kind::ListActions(ListActions {})).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.flow.running.load(Ordering::SeqCst), MAX_PER_CONNECTION);
        f.flow.gate.add_permits(6);
        for _ in 0..6 {
            let r = next_response(&mut f.rx).await;
            assert_eq!(outcome(r.kind.unwrap()), done("unblocked".into()));
        }
        assert_eq!(
            f.flow.most_running.load(Ordering::SeqCst),
            MAX_PER_CONNECTION
        );
    }

    #[tokio::test]
    async fn the_daemon_runs_sixteen_actions_at_once() {
        let mut f = fixture(Quotas::default());
        // Other connections' actions, sharing the daemon's limit.
        let mut others = Vec::new();
        for _ in 0..5 {
            let (_server, mut conn, rx) = test_server_conn(Arc::clone(&f.node));
            conn.shared = Arc::clone(&f.conn.shared);
            for id in 0..4 {
                assert!(
                    conn.handle(Request {
                        id,
                        kind: Some(run_req("t.block", vec![]))
                    })
                    .await
                );
            }
            others.push((conn, rx));
        }
        let flow = Arc::clone(&f.flow);
        wait_until(|| flow.running.load(Ordering::SeqCst) == MAX_PER_DAEMON).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.flow.running.load(Ordering::SeqCst), MAX_PER_DAEMON);
        f.flow.gate.add_permits(20);
        for (_, rx) in &mut others {
            for _ in 0..4 {
                next_response(rx).await;
            }
        }
        assert_eq!(f.flow.most_running.load(Ordering::SeqCst), MAX_PER_DAEMON);
        drop(f.rx.try_recv());
    }

    #[tokio::test]
    async fn a_closed_connection_cancels_its_action_at_the_next_host_call() {
        let mut f = fixture(Quotas::default());
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(run_req("t.block", vec![]))
                })
                .await
        );
        let flow = Arc::clone(&f.flow);
        wait_until(|| flow.running.load(Ordering::SeqCst) == 1).await;
        f.conn.actions = ConnActions::new();
        f.flow.gate.add_permits(1);
        wait_until(|| !flow.after_gate.lock().unwrap().is_empty()).await;
        assert_eq!(f.flow.after_gate.lock().unwrap()[0], "Err(Cancelled)");
    }

    #[tokio::test]
    async fn storage_is_the_modules_own_in_the_node() {
        let mut f = fixture(Quotas::default());
        assert_eq!(
            outcome(call(&mut f, 1, run_req("t.store", vec![])).await),
            done("v".into())
        );
        assert_eq!(f.node.kv_get("t", "k").unwrap().as_deref(), Some(&b"v"[..]));
    }

    fn argv(items: &[&str]) -> Value {
        Value::List(fleet_proto::StringList {
            items: items.iter().map(|s| (*s).to_string()).collect(),
        })
    }

    #[tokio::test]
    async fn exec_runs_on_the_node_with_the_modules_env() {
        let mut f = fixture(Quotas::default());
        let got = outcome(
            call(
                &mut f,
                1,
                run_req(
                    "t.exec",
                    vec![(
                        "argv",
                        argv(&["sh", "-c", "echo $T_VAR; echo err >&2; exit 3"]),
                    )],
                ),
            )
            .await,
        );
        assert_eq!(got, done(r#"Some(3) "set\n" "err\n" false"#.into()));
    }

    #[tokio::test]
    async fn exec_is_held_to_the_modules_capabilities() {
        let mut f = fixture(Quotas::default());
        let e = error_text(call(&mut f, 1, run_req("t.exec", vec![("argv", argv(&["ls"]))])).await);
        assert!(e.starts_with("forbidden:") && e.contains("exec:ls"), "{e}");
    }

    #[tokio::test]
    async fn read_file_and_list_dir_read_the_node_under_the_modules_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("f.txt"), b"hello").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        let mut f = fixture(Quotas::default());
        f.flow = Arc::new(TestFlow {
            read_root: root.to_string_lossy().into_owned(),
            ..TestFlow::default()
        });
        let (server, conn, rx) = test_server_conn(Arc::clone(&f.node));
        server.shared.actions.preset(vec![f.flow.clone()]);
        (f._server, f.conn, f.rx) = (server, conn, rx);
        let file = root.join("f.txt").to_string_lossy().into_owned();
        let got = outcome(
            call(
                &mut f,
                1,
                run_req("t.read", vec![("path", Value::String(file))]),
            )
            .await,
        );
        assert_eq!(got, done("ell 5 false".into()));
        let d = root.to_string_lossy().into_owned();
        let got = outcome(call(&mut f, 2, run_req("t.ls", vec![("path", Value::String(d))])).await);
        assert_eq!(got, done("f.txt:File sub:Dir".into()));
        let e = error_text(
            call(
                &mut f,
                3,
                run_req("t.read", vec![("path", Value::String("/etc/hosts".into()))]),
            )
            .await,
        );
        assert!(e.starts_with("forbidden:"), "{e}");
        let missing = root.join("nope").to_string_lossy().into_owned();
        let e = error_text(
            call(
                &mut f,
                4,
                run_req("t.read", vec![("path", Value::String(missing))]),
            )
            .await,
        );
        assert!(!e.starts_with("forbidden:") && !e.is_empty(), "{e}");
    }

    fn git(cwd: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn git_worktree_runs_end_to_end_through_the_node() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let main = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", "repo"]);
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git(&main, &["add", "-A"]);
        git(&main, &["commit", "-qm", "init"]);
        let config = format!(
            "[modules.git-worktree]\nroot = \"{}/wt\"\nfetch_base = false\n",
            root.display()
        );
        let flow = Arc::new(GitWorktree::new(Arc::new(move || Settings {
            config: Some(config.clone()),
            home: "/nonexistent".into(),
        })));
        let mut f = fixture(Quotas::default());
        let (server, conn, rx) = test_server_conn(Arc::clone(&f.node));
        server.shared.actions.preset(vec![flow]);
        (f._server, f.conn, f.rx) = (server, conn, rx);
        let main_s = main.to_string_lossy().into_owned();

        let Outcome::Spawned(s) = outcome(
            call(
                &mut f,
                1,
                run_req(
                    "git-worktree.new-agent",
                    vec![
                        ("slug", Value::String("e2e".into())),
                        ("command", argv(&["/bin/sh", "-c", "echo hi > made.txt"])),
                        ("repo", Value::String(main_s.clone())),
                    ],
                ),
            )
            .await,
        ) else {
            panic!("not spawned");
        };
        let agent = s.agent.unwrap();
        let wt = format!("{}/wt/e2e", root.display());
        assert_eq!(agent.labels.get("git.worktree"), Some(&wt));
        assert_eq!(agent.labels.get("git.repo"), Some(&main_s));
        let node = Arc::clone(&f.node);
        wait_until(|| {
            node.list()
                .unwrap()
                .iter()
                .any(|a| a.id == agent.id && a.state() == fleet_proto::AgentState::Exited)
        })
        .await;

        let id = Value::Int(agent.id as i64);
        let Outcome::View(v) = outcome(
            call(
                &mut f,
                2,
                run_req("git-worktree.diff", vec![("agent", id.clone())]),
            )
            .await,
        ) else {
            panic!("not a view");
        };
        let Some(fleet_proto::view::Kind::Diff(d)) = v.kind else {
            panic!("not a diff");
        };
        assert_eq!(d.files.len(), 1);
        assert_eq!(d.files[0].new_path, "made.txt");
        assert_eq!(d.title, "e2e · fleet/e2e");

        let Outcome::Refused(r) = outcome(
            call(
                &mut f,
                3,
                run_req("git-worktree.archive", vec![("agent", id.clone())]),
            )
            .await,
        ) else {
            panic!("not refused");
        };
        assert!(r.reason.contains("untracked"), "{}", r.reason);
        let Outcome::Done(_) = outcome(
            call(
                &mut f,
                4,
                run_req(
                    "git-worktree.archive",
                    vec![("agent", id), ("force", Value::Bool(true))],
                ),
            )
            .await,
        ) else {
            panic!("not archived");
        };
        assert!(!std::path::Path::new(&wt).exists());
        assert!(
            f.node.list().unwrap().is_empty(),
            "the ended agent is forgotten"
        );
        assert_eq!(
            f.node.kv_keys("git-worktree", "wt/").unwrap(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn actions_are_refused_while_fleetd_restarts() {
        let mut f = fixture(Quotas::default());
        let restarts = super::super::Restarts(Arc::clone(&f.conn.shared));
        let stopped = restarts.stop_requests(std::time::Instant::now() + Duration::from_secs(5));
        assert!(stopped.is_some());
        let e = error_text(call(&mut f, 1, run_req("t.echo", vec![])).await);
        assert_eq!(e, "fleetd is restarting");
    }

    /// A user's connection to a node whose only module is `module.toml`
    /// text, loaded as a manifest-only module (slice 3).
    fn manifest_fixture(text: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let (server, conn, rx) = test_server_conn(Arc::clone(&node));
        let package =
            fleet_module::package::parse(text, &[fleet_module::package::LOCAL_NODE]).unwrap();
        let module = Arc::new(fleet_module::package::ManifestModule::new(package));
        server.shared.actions.preset(vec![module]);
        Fixture {
            _dir: dir,
            node,
            flow: Arc::new(TestFlow::default()),
            conn,
            rx,
            _server: server,
        }
    }

    /// `kind` (a `RunAction`) from `/`, a cwd that exists.
    fn at_root(mut kind: request::Kind) -> request::Kind {
        if let request::Kind::RunAction(r) = &mut kind {
            r.cwd = "/".into();
        }
        kind
    }

    const PRINTF: &str = r#"
schema = 1
name = "say"
version = "1"
api = "fleet:module@1"

[core]
capabilities = ["exec:printf"]

[[core.actions]]
name = "say.it"
title = "Say it"
callers = ["user", "agents"]
run = ["printf", "[%s]", "{text}"]
params = [{ key = "text", kind = "string", required = true }]

[[core.actions]]
name = "say.mine"
run = ["printf", "mine"]
"#;

    #[tokio::test]
    async fn a_manifest_only_action_execs_on_the_node_without_a_shell() {
        let mut f = manifest_fixture(PRINTF);
        let all = names(call(&mut f, 1, request::Kind::ListActions(ListActions {})).await);
        assert_eq!(all, ["say.it", "say.mine"]);
        let got = outcome(
            call(
                &mut f,
                2,
                at_root(run_req(
                    "say.it",
                    vec![("text", Value::String("a b; echo $HOME".into()))],
                )),
            )
            .await,
        );
        let Outcome::View(v) = got else {
            panic!("{got:?}")
        };
        assert_eq!(
            v.kind,
            Some(fleet_proto::view::Kind::Text(fleet_proto::TextView {
                title: "Say it".into(),
                text: "[a b; echo $HOME]".into(),
            }))
        );
        let e = error_text(call(&mut f, 3, at_root(run_req("say.it", vec![]))).await);
        assert!(e.contains("\"text\""), "{e}");

        // An agent: held to `callers` as for a native action.
        let a = f.node.spawn(sleeper(&[])).unwrap().id;
        as_agent(&mut f, a);
        let theirs = names(call(&mut f, 4, request::Kind::ListActions(ListActions {})).await);
        assert_eq!(theirs, ["say.it"]);
        let e = error_text(call(&mut f, 5, at_root(run_req("say.mine", vec![]))).await);
        assert!(e.starts_with("forbidden:"), "{e}");
    }

    /// Instance `generation` of module `g` (slice 4): `g.which` says which
    /// instance ran it, and the first instance's waits for `gate`; later
    /// instances also have `g.new`.
    struct Gen {
        generation: usize,
        gate: Arc<Semaphore>,
        started: Arc<AtomicUsize>,
    }

    impl Module for Gen {
        fn id(&self) -> &str {
            "g"
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Manifest::parse(&[])
        }
        fn actions(&self) -> Vec<ActionSpec> {
            let named = |name: &str| ActionSpec {
                name: format!("g.{name}"),
                callers: ActionCallers::UserAndAgents as i32,
                ..Default::default()
            };
            let mut all = vec![named("which")];
            if self.generation > 1 {
                all.push(named("new"));
            }
            all
        }
        fn run<'a>(
            &'a self,
            _host: &'a dyn Host,
            _call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async move {
                self.started.fetch_add(1, Ordering::SeqCst);
                if self.generation == 1 {
                    self.gate.acquire().await.unwrap().forget();
                }
                Ok(done(format!("instance {}", self.generation)))
            })
        }
    }

    fn message(kind: response::Kind) -> String {
        match outcome(kind) {
            Outcome::Done(d) => d.message,
            other => panic!("{other:?}"),
        }
    }

    fn list_req() -> request::Kind {
        request::Kind::ListActions(ListActions {})
    }

    fn reload_req() -> request::Kind {
        request::Kind::ModuleReload(fleet_proto::ModuleReload::default())
    }

    #[tokio::test]
    async fn a_call_in_flight_during_a_reload_finishes_on_the_old_instance() {
        let mut f = fixture(Quotas::default());
        let gate = Arc::new(Semaphore::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let generations = AtomicUsize::new(0);
        let (g, s) = (Arc::clone(&gate), Arc::clone(&started));
        f._server.shared.actions.preset_with(move || {
            let generation = generations.fetch_add(1, Ordering::SeqCst) + 1;
            vec![Arc::new(Gen {
                generation,
                gate: Arc::clone(&g),
                started: Arc::clone(&s),
            }) as Arc<dyn Module>]
        });
        assert_eq!(names(call(&mut f, 1, list_req()).await), ["g.which"]);

        // A call that waits inside the first instance.
        let first = Request {
            id: 2,
            kind: Some(run_req("g.which", vec![])),
        };
        assert!(f.conn.handle(first).await);
        wait_until(|| started.load(Ordering::SeqCst) == 1).await;

        let response::Kind::InstalledModules(_) = call(&mut f, 3, reload_req()).await else {
            panic!("reload failed");
        };
        let all = names(call(&mut f, 4, list_req()).await);
        assert_eq!(all, ["g.which", "g.new"], "new calls see the new actions");
        let next = call(&mut f, 5, run_req("g.which", vec![])).await;
        assert_eq!(message(next), "instance 2");

        gate.add_permits(1);
        let r = next_response(&mut f.rx).await;
        assert_eq!(r.id, 2);
        assert_eq!(message(r.kind.unwrap()), "instance 1");
    }

    #[tokio::test]
    async fn the_registry_is_not_built_until_the_first_list_actions() {
        let mut f = fixture(Quotas::default());
        // Requests that are not about modules build nothing (a user's
        // spawn does, to ask the spawn hooks, as before slice 4).
        let ls = request::Kind::List(fleet_proto::ListAgents::default());
        let response::Kind::Agents(_) = call(&mut f, 1, ls).await else {
            panic!("not listed");
        };
        assert_eq!(f._server.shared.actions.builds(), 0);
        names(call(&mut f, 2, list_req()).await);
        assert_eq!(f._server.shared.actions.builds(), 1);
        names(call(&mut f, 3, list_req()).await);
        assert_eq!(f._server.shared.actions.builds(), 1, "built once");
    }

    /// Installs the package in `module.toml` text `text` through
    /// `ModuleAdd`, approving its plan (requests `id` and `id + 1`).
    async fn install(f: &mut Fixture, id: u64, text: &str) -> (tempfile::TempDir, response::Kind) {
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("module.toml"), text).unwrap();
        let source = src.path().to_string_lossy().into_owned();
        let add = |approve_hash: String| {
            request::Kind::ModuleAdd(fleet_proto::ModuleAdd {
                source: source.clone(),
                approve_hash,
            })
        };
        let response::Kind::ModulePlan(plan) = call(f, id, add(String::new())).await else {
            panic!("no plan");
        };
        let answer = call(f, id + 1, add(plan.hash)).await;
        (src, answer)
    }

    fn enable_req(name: &str) -> request::Kind {
        request::Kind::ModuleEnable(fleet_proto::ModuleEnable { name: name.into() })
    }

    fn disable_req(name: &str) -> request::Kind {
        request::Kind::ModuleDisable(fleet_proto::ModuleDisable { name: name.into() })
    }

    fn has_say(all: Vec<String>) -> bool {
        all.iter().any(|a| a.starts_with("say."))
    }

    #[tokio::test]
    async fn enable_disable_and_reload_swap_installed_modules_live() {
        let mut f = fixture(Quotas::default());
        assert!(!has_say(names(call(&mut f, 1, list_req()).await)));
        let (_src, added) = install(&mut f, 2, PRINTF).await;
        let response::Kind::ModulePlan(p) = added else {
            panic!("{added:?}");
        };
        assert!(p.done);
        assert!(
            has_say(names(call(&mut f, 4, list_req()).await)),
            "installed"
        );

        let response::Kind::Ack(_) = call(&mut f, 5, disable_req("say")).await else {
            panic!("not disabled");
        };
        assert!(
            !has_say(names(call(&mut f, 6, list_req()).await)),
            "disabled"
        );
        let e = error_text(call(&mut f, 7, at_root(run_req("say.mine", vec![]))).await);
        assert!(e.contains("no action"), "{e}");

        let response::Kind::Ack(_) = call(&mut f, 8, enable_req("say")).await else {
            panic!("not enabled");
        };
        assert!(has_say(names(call(&mut f, 9, list_req()).await)), "enabled");
        let ran = call(&mut f, 10, at_root(run_req("say.mine", vec![]))).await;
        let Outcome::View(_) = outcome(ran) else {
            panic!("did not run");
        };

        // A folder edited in place: reload drops the module and says why;
        // put back, the next reload loads it again.
        let installed = f._dir.path().join("modules/say/module.toml");
        let original = std::fs::read_to_string(&installed).unwrap();
        std::fs::write(&installed, format!("{original}\n# edited\n")).unwrap();
        let response::Kind::InstalledModules(m) = call(&mut f, 11, reload_req()).await else {
            panic!("reload failed");
        };
        assert!(m.modules[0].problem.contains("changed"), "{m:?}");
        assert!(
            !has_say(names(call(&mut f, 12, list_req()).await)),
            "unloaded"
        );
        std::fs::write(&installed, original).unwrap();
        let response::Kind::InstalledModules(m) = call(&mut f, 13, reload_req()).await else {
            panic!("reload failed");
        };
        assert_eq!(m.modules[0].problem, "");
        assert!(
            has_say(names(call(&mut f, 14, list_req()).await)),
            "reloaded"
        );

        let rm = request::Kind::ModuleRemove(fleet_proto::ModuleRemove {
            name: "say".into(),
            purge: false,
        });
        let response::Kind::Ack(_) = call(&mut f, 15, rm).await else {
            panic!("not removed");
        };
        assert!(
            !has_say(names(call(&mut f, 16, list_req()).await)),
            "removed"
        );
    }

    #[tokio::test]
    async fn run_action_runs_as_the_caller_and_nests_only_so_deep() {
        let mut f = fixture(Quotas::default());
        let flow = Arc::new(TestFlow::default());
        f._server
            .shared
            .actions
            .preset(vec![Arc::clone(&flow) as Arc<dyn Module>]);
        let e = error_text(call(&mut f, 1, at_root(run_req("t.nest", vec![]))).await);
        assert!(e.contains("nested more than 8 deep"), "{e}");
        assert_eq!(
            flow.nested.load(Ordering::SeqCst),
            9,
            "the call and 8 nested"
        );
    }

    /// A WASM package (the host crate's test component) with one action.
    const WASM: &str = r#"
schema = 1
name = "fixture"
version = "1"
api = "fleet:module@1"

[core]
wasm = "fixture.wasm"

[[core.actions]]
name = "fixture.echo"
"#;

    /// The test component. Never call one of its actions in this test
    /// binary: the engine is process-wide, and
    /// `installed_wasm_modules_load_lazily_and_reload_swaps_them` checks
    /// that nothing started it (WASM calls are in `tests/modules.rs`).
    const FIXTURE_WASM: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fleet-module-host/tests/fixtures/fixture.wasm"
    );

    /// No WASM call runs in this test binary (they are in
    /// `tests/modules.rs`, against a real daemon), so the process-wide
    /// engine tells whether loading, listing or reloading one started it.
    #[tokio::test]
    async fn installed_wasm_modules_load_lazily_and_reload_swaps_them() {
        let mut f = fixture(Quotas::default());
        names(call(&mut f, 1, list_req()).await);
        assert!(
            !fleet_module_host::engine_started(),
            "no modules: no engine"
        );

        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("module.toml"), WASM).unwrap();
        std::fs::copy(FIXTURE_WASM, src.path().join("fixture.wasm")).unwrap();
        let source = src.path().to_string_lossy().into_owned();
        let add = |approve_hash: String| {
            request::Kind::ModuleAdd(fleet_proto::ModuleAdd {
                source: source.clone(),
                approve_hash,
            })
        };
        let response::Kind::ModulePlan(plan) = call(&mut f, 2, add(String::new())).await else {
            panic!("no plan");
        };
        let response::Kind::ModulePlan(done) = call(&mut f, 3, add(plan.hash)).await else {
            panic!("not added");
        };
        assert!(done.done);
        let all = names(call(&mut f, 4, list_req()).await);
        assert!(all.contains(&"fixture.echo".to_string()), "{all:?}");
        let actions = &f._server.shared.actions;
        let first = actions.current().unwrap().module("fixture").unwrap();

        let response::Kind::InstalledModules(m) = call(&mut f, 5, reload_req()).await else {
            panic!("reload failed");
        };
        assert_eq!(m.modules[0].problem, "");
        let actions = &f._server.shared.actions;
        let second = actions.current().unwrap().module("fixture").unwrap();
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&first), Arc::as_ptr(&second)),
            "reload built a new instance"
        );

        let response::Kind::Ack(_) = call(&mut f, 6, disable_req("fixture")).await else {
            panic!("not disabled");
        };
        let all = names(call(&mut f, 7, list_req()).await);
        assert!(!all.iter().any(|a| a.starts_with("fixture.")), "{all:?}");
        assert!(!fleet_module_host::engine_started(), "nothing was called");
    }

    /// Stamps `project`, as the built-in projects module does: it loads,
    /// but does not fit a registry with that module (ADR 0144).
    const CLASH: &str = r#"
schema = 1
name = "clash"
version = "1"
api = "fleet:module@1"

[core]
capabilities = ["stamp:project", "exec:printf"]

[[core.actions]]
name = "clash.it"
run = ["printf", "x"]
"#;

    #[tokio::test]
    async fn a_module_that_does_not_fit_the_registry_is_refused_and_left_disabled() {
        let mut f = fixture(Quotas::default());
        let flow = Arc::clone(&f.flow);
        f._server.shared.actions.preset_with(move || {
            vec![
                Arc::clone(&flow) as Arc<dyn Module>,
                Arc::new(Projects::on_this_host()),
            ]
        });
        let (_src, added) = install(&mut f, 1, CLASH).await;
        let e = error_text(added);
        assert!(
            e.contains("\"project\"") && e.contains("left disabled"),
            "{e}"
        );
        let enabled = |f: &Fixture| f.node.module("clash").unwrap().unwrap().enabled;
        assert!(!enabled(&f), "installed, but disabled");
        assert!(!names(call(&mut f, 3, list_req()).await).contains(&"clash.it".to_string()));

        let e = error_text(call(&mut f, 4, enable_req("clash")).await);
        assert!(e.contains("left disabled"), "{e}");
        assert!(!enabled(&f));

        // Turned on behind the daemon's back: listed with why it is out.
        f.node.set_module_enabled("clash", true).unwrap();
        let response::Kind::InstalledModules(m) = call(&mut f, 5, reload_req()).await else {
            panic!("reload failed");
        };
        assert!(m.modules[0].problem.contains("\"project\""), "{m:?}");
        let ls = request::Kind::ModuleList(fleet_proto::ModuleList::default());
        let response::Kind::InstalledModules(m) = call(&mut f, 6, ls).await else {
            panic!("ls failed");
        };
        let clash = m.modules.iter().find(|m| m.name == "clash").unwrap();
        assert!(clash.problem.contains("\"project\""), "{m:?}");
        assert!(!names(call(&mut f, 7, list_req()).await).contains(&"clash.it".to_string()));
    }

    #[tokio::test]
    async fn a_settings_save_reloads_only_when_config_toml_changes() {
        let mut f = fixture(Quotas::default());
        let config = f._dir.path().join("config.toml");
        let builds = |f: &Fixture| f._server.shared.actions.builds();
        let read = || run_req("t.settings", vec![]);
        assert_eq!(message(call(&mut f, 1, read()).await), "Some(5)");
        assert_eq!(message(call(&mut f, 2, read()).await), "Some(5)");
        assert_eq!(builds(&f), 1, "an unchanged file reloads nothing");
        std::fs::write(&config, "[modules.t]\nlimit = 9\n").unwrap();
        assert_eq!(message(call(&mut f, 3, read()).await), "Some(9)");
        assert_eq!(builds(&f), 2, "the save reloaded the registry");
        assert_eq!(message(call(&mut f, 4, read()).await), "Some(9)");
        assert_eq!(builds(&f), 2);
        // An edit of the file that is there.
        std::fs::write(&config, "[modules.t]\nlimit = 12\n").unwrap();
        assert_eq!(message(call(&mut f, 5, read()).await), "Some(12)");
        assert_eq!(builds(&f), 3);
    }

    #[tokio::test]
    async fn without_a_module_declaring_settings_config_toml_is_never_read() {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let (server, _conn, _rx) = test_server_conn_in(Arc::clone(&node), dir.path());
        server.shared.actions.preset_with(|| {
            vec![Arc::new(Gen {
                generation: 2,
                gate: Arc::new(Semaphore::new(1)),
                started: Arc::new(AtomicUsize::new(0)),
            }) as Arc<dyn Module>]
        });
        let loaded = server.shared.actions.loaded(&node);
        assert!(loaded.registry.is_ok());
        assert!(!loaded.watches_config(), "no stat of config.toml per call");
        node.shutdown();
    }
}
