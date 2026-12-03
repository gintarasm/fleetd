//! A subprocess core as a [`Module`] (ADR 0184): `[core] command = [...]`
//! speaking `fleet:module/core@1` as JSON-RPC 2.0 over stdio.
//!
//! One process per module, started on its first call and again on the
//! call after it died. fleetd sends each call as a `run` request; while it
//! runs, the process may call the host with requests that name the call
//! (`params.call`, the `run` request's id). Each host request is answered
//! by the same checked host a WASM guest's import reaches (the WASM host's
//! [`State`]), so the capability checks are the daemon's, not the
//! process's. Messages are one JSON object per line.
//!
//! A process that dies, sends something that is not JSON-RPC, goes over
//! its memory cap or keeps a call past its deadline is stopped; every call
//! in flight on it fails, and the next call starts a new one.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fleet_module::package::{ActionRun, Code, ManifestModule, Package, install};
use fleet_module::{ActionCall, ActionError, ActionOutcome, BoxFuture, Host, Manifest, Module};
use fleet_proto::{ActionSpec, ParamSpec};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch};

use crate::budget::Budget;
use crate::convert;
use crate::rpc::{self, Conv};
use crate::slots::Slots;
use crate::wasm::bindings::fleet::module::{host::Host as _, types as wit};
use crate::wasm::{Job, Limits, State, show_duration, trust_spawned};

/// The longest message a process may send (a line, newline excluded).
const MAX_MESSAGE: usize = 16 << 20;
/// Messages queued for one call, or for the process's stdin: a process
/// that sends more for one call than it waits answers for is stopped, and
/// one that does not read its stdin is waited for (within the deadline).
const QUEUE: usize = 64;
/// How much of its stderr is kept, for the fault message.
const STDERR_TAIL: usize = 2048;
/// How often a process's memory is measured while a call is in flight,
/// where no rlimit holds it (macOS).
#[cfg(target_os = "macos")]
const SAMPLE_EVERY: Duration = Duration::from_millis(50);

/// What the environment of a module's process keeps from fleetd's.
const KEPT_ENV: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR",
];

/// A package's core part that is a subprocess. Its `run` actions are the
/// package's [`ManifestModule`]'s; every other action (except `pane` ones,
/// slice 11) is the process's.
pub struct SubprocessModule {
    manifest_part: ManifestModule,
    /// The package folder: the process's working directory, and where an
    /// `argv[0]` with a `/` is.
    dir: PathBuf,
    argv: Vec<String>,
    limits: Limits,
    /// The content hash the folder must still have each time a process is
    /// started (ADR 0182 §6); `None` skips the check (tests).
    hash: Option<String>,
    process: tokio::sync::Mutex<Option<Arc<Process>>>,
    next_id: AtomicU64,
    slots: Slots,
}

impl SubprocessModule {
    /// `package`'s core part, run from its folder `dir`. Nothing is
    /// started yet. `Err` when the package has no `command`.
    pub fn new(package: Package, dir: PathBuf, limits: Limits) -> Result<SubprocessModule, String> {
        let Code::Command(argv) = &package.core.code else {
            return Err(format!("module {}: [core] names no command", package.name));
        };
        Ok(SubprocessModule {
            argv: argv.clone(),
            manifest_part: ManifestModule::new(package),
            dir,
            limits,
            hash: None,
            process: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(0),
            slots: Slots::new(limits.max_calls),
        })
    }

    /// Checks, before each start, that the folder still hashes to `hash`
    /// (its installed record), so what runs is what was approved.
    pub fn with_hash(mut self, hash: String) -> SubprocessModule {
        self.hash = Some(hash);
        self
    }

    pub fn package(&self) -> &Package {
        self.manifest_part.package()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// How many calls hold one of its call slots.
    pub fn calls_running(&self) -> usize {
        self.slots.busy()
    }

    /// The running process's id, if one runs.
    pub fn pid(&self) -> Option<u32> {
        let slot = self.process.try_lock().ok()?;
        slot.as_ref().filter(|p| !p.shared.is_dead()).map(|p| p.pid)
    }

    fn is_manifest_action(&self, short: &str) -> bool {
        let name = format!("{}.{short}", self.package().name);
        self.package()
            .core
            .actions
            .iter()
            .any(|a| a.spec.name == name && a.run.is_some())
    }

    /// The live process, started now if there is none (or it died).
    async fn process(&self) -> Result<Arc<Process>, ActionError> {
        let mut slot = self.process.lock().await;
        if let Some(p) = slot.as_ref().filter(|p| !p.shared.is_dead()) {
            return Ok(Arc::clone(p));
        }
        *slot = None;
        let id = &self.package().name;
        if let Some(hash) = &self.hash {
            let dir = self.dir.clone();
            let now = tokio::task::spawn_blocking(move || install::hash_dir(&dir))
                .await
                .map_err(|_| ActionError::failed(format!("module {id}: cancelled while starting")))?
                .map_err(|e| ActionError::failed(format!("module {id}: {e}")))?;
            if &now != hash {
                return Err(ActionError::failed(format!(
                    "module {id}: its files changed since it was installed (fleet module update \
                     {id} reinstalls it from its source)"
                )));
            }
        }
        let process = Arc::new(self.start().map_err(|e| {
            ActionError::failed(format!("module {id}: cannot start {}: {e}", self.argv[0]))
        })?);
        *slot = Some(Arc::clone(&process));
        Ok(process)
    }

    fn start(&self) -> std::io::Result<Process> {
        let program = if self.argv[0].contains('/') {
            self.dir.join(&self.argv[0])
        } else {
            PathBuf::from(&self.argv[0])
        };
        let mut cmd = Command::new(program);
        cmd.args(&self.argv[1..])
            .current_dir(&self.dir)
            .env_clear()
            .envs(
                KEPT_ENV
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            )
            .env("FLEET_MODULE", &self.package().name)
            // The package folder is hashed: keep Python's caches out of it.
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group, so stopping it stops what it started too.
            .process_group(0)
            .kill_on_drop(true);
        #[cfg(target_os = "linux")]
        {
            let cap = self.limits.memory_bytes as libc::rlim_t;
            // SAFETY: getrlimit and setrlimit are async-signal-safe; nothing
            // else runs between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    // Never above fleetd's own hard limit (raising it fails).
                    let mut now = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    let hard = if libc::getrlimit(libc::RLIMIT_DATA, &mut now) == 0 {
                        now.rlim_max
                    } else {
                        libc::RLIM_INFINITY
                    };
                    let cap = cap.min(hard);
                    let limit = libc::rlimit {
                        rlim_cur: cap,
                        rlim_max: cap,
                    };
                    if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = cmd.spawn()?;
        Ok(Process::run(child, self.limits.memory_bytes))
    }

    async fn run_child(
        &self,
        host: &dyn Host,
        call: ActionCall,
        deadline: Instant,
    ) -> Result<ActionOutcome, ActionError> {
        let id = self.package().name.clone();
        let name = format!("{id}.{}", call.action);
        let timed_out = || {
            ActionError::fault(format!(
                "{name} timed out after {}",
                show_duration(self.limits.call_timeout)
            ))
        };
        let fault = |why: &str| ActionError::fault(format!("module {id}: {name} faulted: {why}"));

        let process = tokio::time::timeout_at(deadline.into(), self.process())
            .await
            .map_err(|_| timed_out())??;
        // The process died or was stopped: one fault for it, whichever
        // call sees it first; to the others it is a plain failure.
        let died = |why: &str| {
            if process.shared.blame() {
                fault(why)
            } else {
                ActionError::failed(format!("module {id}: {name} failed: {why}"))
            }
        };
        let rid = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut incoming = process.shared.open(rid).map_err(|why| died(&why))?;
        let _route = Route {
            shared: &process.shared,
            id: rid,
        };
        let _busy = Busy::new(&process.busy);
        let request: rpc::Call = convert::call(&call, host.caller()).conv();
        let request = json!({"jsonrpc": "2.0", "id": rid, "method": "run", "params": request});

        let (jobs, mut queue) = mpsc::unbounded_channel::<Job>();
        let mut state = State::new(jobs, Budget::new(0));
        let answered = {
            let talk = async {
                process.send(&request).await;
                while let Some(msg) = incoming.recv().await {
                    match msg {
                        Incoming::Dead(why) => return Err(died(&why)),
                        Incoming::Reply(reply) => {
                            return reply_outcome(reply).map_err(|e| e.or_fault(&fault));
                        }
                        Incoming::Host { id, method, params } => {
                            let answer = host_call(&mut state, &method, params).await;
                            process.send(&response(id, answer)).await;
                        }
                    }
                }
                // Its route was dropped without a word: bury's queue was full.
                Err(died(&process.shared.dead_reason()))
            };
            let serve = async {
                while let Some(job) = queue.recv().await {
                    job(host).await;
                }
                // `state` (holding the sender) outlives `talk`.
                std::future::pending::<()>().await;
            };
            let raced = async {
                tokio::select! {
                    biased;
                    r = talk => r,
                    () = serve => unreachable!("serve never ends"),
                }
            };
            tokio::time::timeout_at(deadline.into(), raced).await
        };
        let outcome = match answered {
            Ok(r) => r?,
            Err(_) => {
                // The process may be stuck on it: stop it, so the next
                // call gets a fresh one. This timeout is the stop's one
                // fault.
                process.shared.blame();
                process.stop(format!("it was stopped: {}", timed_out()));
                return Err(timed_out());
            }
        };
        trust_spawned(outcome, &state.spawned, &name)
    }
}

impl Module for SubprocessModule {
    fn id(&self) -> &str {
        &self.package().name
    }

    fn manifest(&self) -> Result<Manifest, String> {
        Ok(self.package().core.manifest.clone())
    }

    fn actions(&self) -> Vec<ActionSpec> {
        self.package()
            .core
            .actions
            .iter()
            .filter(|a| !matches!(a.run, Some(ActionRun::Pane(_))))
            .map(|a| a.spec.clone())
            .collect()
    }

    fn settings(&self) -> Vec<ParamSpec> {
        self.package().core.settings.clone()
    }

    fn run<'a>(
        &'a self,
        host: &'a dyn Host,
        call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async move {
            let name = format!("{}.{}", self.package().name, call.action);
            let timeout = self.limits.call_timeout;
            let _slot = self
                .slots
                .take(&name, Instant::now() + timeout, timeout)
                .await?;
            // Its own time starts with its slot (ADR 0196 §3).
            let deadline = Instant::now() + timeout;
            if self.is_manifest_action(&call.action) {
                return self.manifest_part.run(host, call).await;
            }
            self.run_child(host, call, deadline).await
        })
    }
}

// ---- the process ----

/// What the reader routes to a call.
enum Incoming {
    /// A host request the process made for this call.
    Host {
        id: Value,
        method: String,
        params: Value,
    },
    /// The process's answer to the call's `run`.
    Reply(Result<Value, Value>),
    /// The process is gone (why).
    Dead(String),
}

#[derive(Default)]
struct Calls {
    /// Set once the process has ended: why.
    dead: Option<String>,
    routes: HashMap<u64, mpsc::Sender<Incoming>>,
}

/// What the process's tasks share with its calls.
#[derive(Default)]
struct Shared {
    calls: Mutex<Calls>,
    /// Why fleetd stopped it, when it did (the first reason wins).
    stopped: Mutex<Option<String>>,
    stderr: Mutex<VecDeque<u8>>,
    /// Set once it has been waited for: its pid may be another's now.
    exited: AtomicBool,
    /// Set once one call was failed as the fault for its death (ADR 0196
    /// §1): the other calls on it fail as plain failures.
    blamed: AtomicBool,
}

/// What became of a message for a call.
enum Routed {
    Sent,
    /// The call has ended (or never was).
    Ended,
    /// The call's queue is full: the process does not wait for answers.
    Full,
}

impl Shared {
    /// Whether the caller is the first to fail a call for this process's
    /// death or stop, and so counts the one fault for it.
    fn blame(&self) -> bool {
        !self.blamed.swap(true, Ordering::SeqCst)
    }

    /// Whether it ended, or is being stopped: no new call goes to it.
    fn is_dead(&self) -> bool {
        self.stopped.lock().unwrap().is_some() || self.calls.lock().unwrap().dead.is_some()
    }

    /// Asks for the process to be stopped, saying why (the first reason
    /// wins). From now on it takes no new call.
    fn stop(&self, stop: &mpsc::UnboundedSender<String>, why: String) {
        self.stopped.lock().unwrap().get_or_insert(why.clone());
        let _ = stop.send(why);
    }

    /// A route for call `id`'s messages; `Err` (why) once the process died.
    fn open(&self, id: u64) -> Result<mpsc::Receiver<Incoming>, String> {
        let mut calls = self.calls.lock().unwrap();
        if let Some(why) = &calls.dead {
            return Err(why.clone());
        }
        let (tx, rx) = mpsc::channel(QUEUE);
        calls.routes.insert(id, tx);
        Ok(rx)
    }

    /// Hands `msg` to call `call`, never waiting.
    fn route(&self, call: u64, msg: Incoming) -> Routed {
        let calls = self.calls.lock().unwrap();
        let Some(tx) = calls.routes.get(&call) else {
            return Routed::Ended;
        };
        match tx.try_send(msg) {
            Ok(()) => Routed::Sent,
            Err(mpsc::error::TrySendError::Full(_)) => Routed::Full,
            Err(mpsc::error::TrySendError::Closed(_)) => Routed::Ended,
        }
    }

    /// Why it died, once it has.
    fn dead_reason(&self) -> String {
        let calls = self.calls.lock().unwrap();
        calls
            .dead
            .clone()
            .unwrap_or_else(|| "its process ended".to_owned())
    }

    /// Marks the process dead and fails every call in flight on it.
    fn bury(&self, why: String) {
        let mut calls = self.calls.lock().unwrap();
        // A full queue's call sees its route closed and asks why.
        for (_, tx) in calls.routes.drain() {
            let _ = tx.try_send(Incoming::Dead(why.clone()));
        }
        calls.dead = Some(why);
    }

    /// The last line it wrote to stderr, if any.
    fn last_words(&self) -> Option<String> {
        let tail = self.stderr.lock().unwrap();
        let bytes: Vec<u8> = tail.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        text.lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
    }
}

/// Removes a call's route when the call ends, however it ends.
struct Route<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for Route<'_> {
    fn drop(&mut self) {
        self.shared.calls.lock().unwrap().routes.remove(&self.id);
    }
}

/// Counts a call in flight, for the memory sampler.
struct Busy<'a>(&'a watch::Sender<usize>);

impl<'a> Busy<'a> {
    fn new(busy: &'a watch::Sender<usize>) -> Busy<'a> {
        busy.send_modify(|n| *n += 1);
        Busy(busy)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// A running process. Dropping it (with the module's last call) stops it.
struct Process {
    pid: u32,
    shared: Arc<Shared>,
    /// Lines to write to its stdin.
    out: mpsc::Sender<Vec<u8>>,
    /// A reason here stops it; dropped, it stops it too.
    stop: mpsc::UnboundedSender<String>,
    /// Calls in flight.
    busy: watch::Sender<usize>,
}

impl Process {
    /// Starts the tasks that serve `child`: a writer, a reader, a stderr
    /// tail, a reaper and (macOS) a memory sampler.
    fn run(mut child: Child, memory_cap: usize) -> Process {
        let pid = child.id().unwrap_or(0);
        let shared = Arc::new(Shared::default());
        let (out, out_rx) = mpsc::channel(QUEUE);
        let (stop, stop_rx) = mpsc::unbounded_channel();
        let (busy, _) = watch::channel(0usize);

        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        tokio::spawn(write(stdin, out_rx));
        let reader = tokio::spawn(read(
            stdout,
            Arc::clone(&shared),
            out.downgrade(),
            stop.downgrade(),
        ));
        let tail = tokio::spawn(tail(stderr, Arc::clone(&shared)));
        #[cfg(target_os = "macos")]
        tokio::spawn(sample(
            pid,
            memory_cap,
            busy.subscribe(),
            Arc::clone(&shared),
            stop.downgrade(),
        ));
        #[cfg(not(target_os = "macos"))]
        let _ = memory_cap;
        tokio::spawn(reap(child, stop_rx, reader, tail, Arc::clone(&shared)));
        Process {
            pid,
            shared,
            out,
            stop,
            busy,
        }
    }

    /// Queues `msg` for its stdin, waiting while the queue is full (a
    /// process that does not read).
    async fn send(&self, msg: &Value) {
        let _ = self.out.send(line_of(msg)).await;
    }

    fn stop(&self, why: String) {
        self.shared.stop(&self.stop, why);
    }
}

fn line_of(msg: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(msg).expect("JSON values serialize");
    line.push(b'\n');
    line
}

async fn write(mut stdin: ChildStdin, mut lines: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
}

/// Reads a line of at most [`MAX_MESSAGE`] bytes into `buf` (without the
/// newline). `Ok(false)` at the end of the stream.
async fn read_line<R: AsyncRead + Unpin>(
    r: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> Result<bool, String> {
    buf.clear();
    loop {
        let chunk = r.fill_buf().await.map_err(|e| e.to_string())?;
        if chunk.is_empty() {
            return Ok(!buf.is_empty());
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if buf.len() + take > MAX_MESSAGE {
            return Err(format!("a message longer than {} MiB", MAX_MESSAGE >> 20));
        }
        buf.extend_from_slice(&chunk[..take]);
        r.consume(if done { take + 1 } else { take });
        if done {
            return Ok(true);
        }
    }
}

/// Routes each message the process sends; stops it at the first one that
/// is not JSON-RPC.
async fn read(
    stdout: tokio::process::ChildStdout,
    shared: Arc<Shared>,
    out: mpsc::WeakSender<Vec<u8>>,
    stop: mpsc::WeakUnboundedSender<String>,
) {
    let stopping = |why: String| {
        if let Some(stop) = stop.upgrade() {
            shared.stop(&stop, why);
        }
    };
    let mut r = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        let msg = match read_line(&mut r, &mut buf).await {
            Ok(false) => return,
            Ok(true) => parse(&buf),
            Err(e) => Err(e),
        };
        let msg = match msg {
            Ok(msg) => msg,
            Err(e) => {
                stopping(format!("it sent a malformed message: {e}"));
                return;
            }
        };
        match msg {
            Parsed::Request {
                call,
                id,
                method,
                params,
            } => {
                let msg = Incoming::Host {
                    id: id.clone(),
                    method,
                    params,
                };
                match shared.route(call, msg) {
                    Routed::Sent => {}
                    Routed::Full => {
                        stopping(format!(
                            "it sent more than {QUEUE} host requests for one call without \
                             waiting for their answers"
                        ));
                        return;
                    }
                    Routed::Ended => {
                        // Answered if there is room; a process that sends
                        // these without reading its stdin loses them.
                        if let Some(out) = out.upgrade() {
                            let ended = Err(HostError::Host(rpc::Error::Cancelled));
                            let _ = out.try_send(line_of(&response(id, ended)));
                        }
                    }
                }
            }
            Parsed::Reply { id, reply } => {
                // A reply to a call that ended (or never was) is dropped.
                if let Routed::Full = shared.route(id, Incoming::Reply(reply)) {
                    stopping(format!(
                        "it sent more than {QUEUE} host requests for one call without \
                         waiting for their answers"
                    ));
                    return;
                }
            }
            Parsed::Notification => {}
        }
    }
}

enum Parsed {
    Request {
        call: u64,
        id: Value,
        method: String,
        params: Value,
    },
    Reply {
        id: u64,
        reply: Result<Value, Value>,
    },
    /// A message without an id: nothing answers it.
    Notification,
}

/// One message, as JSON-RPC 2.0 has it: a request (with `method` and
/// `id`), a notification (`method`, no `id`) or a response (`id` and one
/// of `result` and `error`). A request names its call in `params.call`.
fn parse(line: &[u8]) -> Result<Parsed, String> {
    let shown = |line: &[u8]| {
        let text = String::from_utf8_lossy(line);
        let mut short: String = text.chars().take(80).collect();
        if short.len() < text.len() {
            short.push('…');
        }
        format!("{short:?}")
    };
    let Ok(Value::Object(mut m)) = serde_json::from_slice::<Value>(line) else {
        return Err(format!("{} is not a JSON object", shown(line)));
    };
    if m.get("jsonrpc") != Some(&json!("2.0")) {
        return Err(format!("{} lacks \"jsonrpc\": \"2.0\"", shown(line)));
    }
    if let Some(method) = m.remove("method") {
        let Value::String(method) = method else {
            return Err("a method that is not a string".into());
        };
        let Some(id) = m.remove("id") else {
            return Ok(Parsed::Notification);
        };
        let params = m.remove("params").unwrap_or(Value::Null);
        let Some(call) = params.get("call").and_then(Value::as_u64) else {
            return Err(format!(
                "host request {method:?} names no call (params.call)"
            ));
        };
        return Ok(Parsed::Request {
            call,
            id,
            method,
            params,
        });
    }
    let Some(id) = m.get("id").and_then(Value::as_u64) else {
        return Err(format!("{} is a response without a call's id", shown(line)));
    };
    let reply = match (m.remove("result"), m.remove("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => Err(error),
        _ => {
            return Err(format!(
                "the response to call {id} has neither or both of result and error"
            ));
        }
    };
    Ok(Parsed::Reply { id, reply })
}

/// Keeps the last [`STDERR_TAIL`] bytes of the process's stderr.
async fn tail(stderr: tokio::process::ChildStderr, shared: Arc<Shared>) {
    let mut r = BufReader::new(stderr);
    loop {
        let chunk = match r.fill_buf().await {
            Ok([]) | Err(_) => return,
            Ok(chunk) => chunk,
        };
        let n = chunk.len();
        {
            let mut tail = shared.stderr.lock().unwrap();
            tail.extend(chunk.iter().copied());
            let over = tail.len().saturating_sub(STDERR_TAIL);
            tail.drain(..over);
        }
        r.consume(n);
    }
}

/// Waits for the process to end, or stops it when asked (or when the
/// [`Process`] is dropped), then fails the calls in flight saying why.
async fn reap(
    mut child: Child,
    mut stop: mpsc::UnboundedReceiver<String>,
    mut reader: tokio::task::JoinHandle<()>,
    mut tail: tokio::task::JoinHandle<()>,
    shared: Arc<Shared>,
) {
    let pid = child.id();
    let status = tokio::select! {
        status = child.wait() => {
            // What it started dies with it. Its group outlives it only
            // while a member lives, so the id is not another's yet.
            if let Some(pid) = pid {
                // SAFETY: a plain syscall on the child's own group.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            }
            status
        }
        why = stop.recv() => {
            if let Some(why) = why {
                shared.stopped.lock().unwrap().get_or_insert(why);
            }
            if let Some(pid) = child.id() {
                // SAFETY: a plain syscall; the group is the child's own
                // (`process_group(0)`) and it is not reaped yet.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            }
            let _ = child.start_kill();
            child.wait().await
        }
    };
    shared.exited.store(true, Ordering::SeqCst);
    // Let the reader route what the process wrote before it ended, and the
    // tail keep its last words (not for ever: something that escaped its
    // group may hold the pipes open).
    let drained = async {
        let _ = (&mut reader).await;
        let _ = (&mut tail).await;
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), drained).await;
    reader.abort();
    tail.abort();
    let stopped = shared.stopped.lock().unwrap().clone();
    let mut why = stopped.unwrap_or_else(|| match status {
        Ok(status) => ended(status),
        Err(e) => format!("its process could not be waited for: {e}"),
    });
    if let Some(words) = shared.last_words() {
        why.push_str(&format!("; its stderr ends with {words:?}"));
    }
    shared.bury(why);
}

fn ended(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("its process exited with code {code}"),
        (None, Some(signal)) => format!("its process was killed by signal {signal}"),
        (None, None) => format!("its process ended ({status})"),
    }
}

/// Measures the process's memory while a call is in flight and stops it
/// over `cap` (macOS has no rlimit that holds it, ADR 0184).
#[cfg(target_os = "macos")]
async fn sample(
    pid: u32,
    cap: usize,
    mut busy: watch::Receiver<usize>,
    shared: Arc<Shared>,
    stop: mpsc::WeakUnboundedSender<String>,
) {
    loop {
        if busy.wait_for(|n| *n > 0).await.is_err() {
            return;
        }
        while *busy.borrow() > 0 {
            if shared.exited.load(Ordering::SeqCst) {
                return;
            }
            let over = footprint(pid).is_some_and(|bytes| bytes > cap as u64);
            // Measured before it was waited for, so it was this process.
            if over && !shared.exited.load(Ordering::SeqCst) {
                if let Some(stop) = stop.upgrade() {
                    let why = format!("it went over the module's memory cap ({} MiB)", cap >> 20);
                    shared.stop(&stop, why);
                }
                return;
            }
            tokio::time::sleep(SAMPLE_EVERY).await;
        }
    }
}

/// The process's physical footprint (what Activity Monitor shows as its
/// memory), or `None` when it cannot be read.
#[cfg(target_os = "macos")]
fn footprint(pid: u32) -> Option<u64> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a rusage_info_v2, the flavor asked for.
    let r = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast(),
        )
    };
    (r == 0).then_some(info.ri_phys_footprint)
}

// ---- calls ----

/// Why a call's reply is not an outcome.
enum ReplyError {
    /// The process's own error, for the caller as it is.
    Action(ActionError),
    /// A reply that breaks the protocol: a fault.
    Fault(String),
}

impl ReplyError {
    fn or_fault(self, fault: &impl Fn(&str) -> ActionError) -> ActionError {
        match self {
            ReplyError::Action(e) => e,
            ReplyError::Fault(why) => fault(&why),
        }
    }
}

fn reply_outcome(reply: Result<Value, Value>) -> Result<ActionOutcome, ReplyError> {
    match reply {
        Ok(result) => {
            let outcome: rpc::Outcome = serde_json::from_value(result)
                .map_err(|e| ReplyError::Fault(format!("its reply is not an outcome: {e}")))?;
            Ok(convert::outcome_from_wit(outcome.conv()))
        }
        Err(error) => {
            #[derive(Deserialize)]
            struct RpcError {
                #[serde(default)]
                message: String,
                #[serde(default)]
                data: Option<rpc::Error>,
            }
            let e: RpcError = serde_json::from_value(error)
                .map_err(|e| ReplyError::Fault(format!("its error reply is malformed: {e}")))?;
            Err(ReplyError::Action(match e.data {
                Some(error) => convert::error_from_wit(error.conv()),
                None => ActionError::failed(e.message),
            }))
        }
    }
}

/// How a host request fails.
enum HostError {
    /// The host's own error (a refusal, a failure).
    Host(rpc::Error),
    /// No such host call.
    NoMethod(String),
    /// Its params do not fit the call.
    BadParams(String),
}

/// The response to host request `id`.
fn response(id: Value, answer: Result<Value, HostError>) -> Value {
    let (code, message, data) = match answer {
        Ok(result) => return json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(HostError::Host(e)) => {
            let (code, message) = match &e {
                rpc::Error::Forbidden(m) => (1, m.clone()),
                rpc::Error::Invalid(m) => (2, m.clone()),
                rpc::Error::Failed(m) => (3, m.clone()),
                rpc::Error::Cancelled => (4, "cancelled".to_owned()),
            };
            (code, message, e)
        }
        Err(HostError::NoMethod(m)) => (-32601, m.clone(), rpc::Error::Invalid(m)),
        Err(HostError::BadParams(m)) => (-32602, m.clone(), rpc::Error::Invalid(m)),
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message, "data": data},
    })
}

fn args<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, HostError> {
    serde_json::from_value(params).map_err(|e| HostError::BadParams(format!("{method}: {e}")))
}

/// The host's answer as JSON.
fn answer<J: serde::Serialize, W: Conv<J>>(r: Result<W, wit::Error>) -> Result<Value, HostError> {
    match r {
        Ok(v) => Ok(serde_json::to_value(v.conv()).expect("JSON values serialize")),
        Err(e) => Err(HostError::Host(e.conv())),
    }
}

/// Runs host request `method` on the call's checked host (through
/// `state`, as a WASM guest's import does).
async fn host_call(state: &mut State, method: &str, params: Value) -> Result<Value, HostError> {
    // Each request's params: the WIT function's, by name, and `call`.
    macro_rules! params {
        ($($field:ident: $ty:ty),* $(,)?) => {{
            #[derive(Deserialize)]
            #[serde(rename_all = "kebab-case", deny_unknown_fields)]
            #[allow(dead_code)]
            struct P { call: u64, $($field: $ty,)* }
            args::<P>(method, params)?
        }};
    }
    match method {
        "exec" => {
            let p = params!(req: rpc::ExecRequest);
            answer::<rpc::ExecOutput, _>(state.exec(p.req.conv()).await)
        }
        "read-file" => {
            let p = params!(path: String, offset: u64, max_bytes: u64);
            answer::<rpc::FileData, _>(state.read_file(p.path, p.offset, p.max_bytes).await)
        }
        "list-dir" => {
            let p = params!(path: String, max_entries: u32);
            answer::<rpc::DirListing, _>(state.list_dir(p.path, p.max_entries).await)
        }
        "spawn" => {
            let p = params!(req: rpc::SpawnRequest);
            answer::<rpc::Agent, _>(state.spawn(p.req.conv()).await)
        }
        "check-spawn" => {
            params!();
            answer::<(), _>(state.check_spawn().await)
        }
        "list-agents" => {
            let p = params!(selector: Vec<(String, String)>);
            answer::<Vec<rpc::Agent>, _>(state.list_agents(p.selector).await)
        }
        "running-agents" => {
            params!();
            answer::<Vec<rpc::Agent>, _>(state.running_agents().await)
        }
        "set-labels" => {
            let p = params!(agent: u64, set: Vec<(String, String)>, remove: Vec<String>);
            answer::<(), _>(state.set_labels(p.agent, p.set, p.remove).await)
        }
        "forget" => {
            let p = params!(ids: Vec<u64>);
            answer::<rpc::Forgotten, _>(state.forget(p.ids).await)
        }
        "settings" => {
            params!();
            answer::<Vec<rpc::Param>, _>(state.settings().await)
        }
        "storage-get" => {
            let p = params!(key: String);
            answer::<Option<rpc::Bytes>, _>(state.storage_get(p.key).await)
        }
        "storage-put" => {
            let p = params!(key: String, value: rpc::Bytes);
            answer::<(), _>(state.storage_put(p.key, p.value.0).await)
        }
        "storage-delete" => {
            let p = params!(key: String);
            answer::<bool, _>(state.storage_delete(p.key).await)
        }
        "storage-keys" => {
            let p = params!(prefix: String);
            answer::<Vec<String>, _>(state.storage_keys(p.prefix).await)
        }
        "notify" => {
            let p = params!(title: String, body: String);
            answer::<(), _>(state.notify(p.title, p.body).await)
        }
        "message" => {
            let p = params!(agent: u64, text: String);
            answer::<(), _>(state.message(p.agent, p.text).await)
        }
        "run-action" => {
            let p = params!(name: String, params: Vec<rpc::Param>, cwd: String);
            answer::<rpc::Outcome, _>(state.run_action(p.name, p.params.conv(), p.cwd).await)
        }
        other => Err(HostError::NoMethod(format!("no host call {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_parse_or_say_why_not() {
        let req = br#"{"jsonrpc":"2.0","id":"h1","method":"exec","params":{"call":4}}"#;
        assert!(matches!(
            parse(req),
            Ok(Parsed::Request { call: 4, ref method, .. }) if method == "exec"
        ));
        let reply = br#"{"jsonrpc":"2.0","id":4,"result":{"done":"x"}}"#;
        assert!(matches!(
            parse(reply),
            Ok(Parsed::Reply {
                id: 4,
                reply: Ok(_)
            })
        ));
        let note = br#"{"jsonrpc":"2.0","method":"log","params":{}}"#;
        assert!(matches!(parse(note), Ok(Parsed::Notification)));
        for (bad, says) in [
            (&b"not json"[..], "not a JSON object"),
            (br#"[1]"#, "not a JSON object"),
            (br#"{"id":1,"result":1}"#, "jsonrpc"),
            (
                br#"{"jsonrpc":"2.0","id":"h","method":"exec","params":{}}"#,
                "names no call",
            ),
            (br#"{"jsonrpc":"2.0","id":1,"result":1,"error":{}}"#, "both"),
            (
                br#"{"jsonrpc":"2.0","id":"x","result":1}"#,
                "without a call's id",
            ),
        ] {
            match parse(bad) {
                Err(e) => assert!(e.contains(says), "{e:?} lacks {says:?}"),
                Ok(_) => panic!("{:?} parsed", String::from_utf8_lossy(bad)),
            }
        }
    }

    #[tokio::test]
    async fn a_line_longer_than_the_cap_is_refused() {
        let long = vec![b'x'; MAX_MESSAGE + 1];
        let mut r = BufReader::new(&long[..]);
        let mut buf = Vec::new();
        let e = read_line(&mut r, &mut buf).await.unwrap_err();
        assert!(e.contains("longer than"), "{e}");
        let mut r = BufReader::new(&b"a\nb"[..]);
        assert!(read_line(&mut r, &mut buf).await.unwrap());
        assert_eq!(buf, b"a");
        assert!(read_line(&mut r, &mut buf).await.unwrap());
        assert_eq!(buf, b"b");
        assert!(!read_line(&mut r, &mut buf).await.unwrap());
    }

    #[test]
    fn host_errors_carry_their_kind() {
        let r = response(
            json!("h1"),
            Err(HostError::Host(rpc::Error::Forbidden("no".into()))),
        );
        assert_eq!(
            r,
            json!({"jsonrpc": "2.0", "id": "h1",
                   "error": {"code": 1, "message": "no", "data": {"forbidden": "no"}}})
        );
        let r = response(
            json!(2),
            Err(HostError::NoMethod("no host call \"x\"".into())),
        );
        assert_eq!(r["error"]["code"], -32601);
    }
}
