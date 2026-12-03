//! Module terminal panes (ADR 0187): a PTY in fleetd running a module's
//! `pane = [...]` argv for the connection that opened it.
//!
//! A pane is not an agent: it is not in the node at all (no row, so never
//! in `ListAgents`, the graph, quotas, mailboxes or history), and only its
//! connection gets its output or writes to it. Its output goes out raw as
//! `PaneOutput` events; the client runs its own terminal. Closing the
//! connection kills its panes.
//!
//! Panes run on a [`PtyHost`] of their own, made on the first open: with
//! no pane open, nothing here exists and the agents' PTY, input and render
//! paths are untouched (they share no state with it).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use fleet_node::pty::{AgentId, CommandSpec, OutputSink, PtyHost};
use fleet_proto::{
    Ack, ClosePane, Event, Frame, OpenPane, PaneClosed, PaneInput, PaneOpened, PaneOutput,
    PaneResize, RunAction, event, response,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use super::{Connection, action, error};

/// Panes one connection may have open at once.
pub(super) const MAX_PER_CONNECTION: usize = 8;
/// The size a pane opens at when the request gives none.
const DEFAULT_SIZE: (u16, u16) = (80, 24);
/// The `TERM` a pane runs with, as agents' default.
const TERM: &str = "xterm-256color";
/// Output chunks queued between a pane's reader and its connection; a
/// client that stops reading stalls its own panes, nothing else.
const QUEUE: usize = 64;
/// Input chunks queued for a pane; past that, `PaneInput` is refused.
const INPUT_QUEUE: usize = 64;
/// How long a killed pane has after SIGHUP and SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Every pane's PTY host, made on the first open.
static HOST: OnceLock<PtyHost> = OnceLock::new();
/// The daemon's next pane id (never reused while it runs).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The panes running now, for [`kill_all`].
static LIVE: Mutex<BTreeMap<u64, AgentId>> = Mutex::new(BTreeMap::new());

fn host() -> &'static PtyHost {
    HOST.get_or_init(PtyHost::new)
}

fn live() -> MutexGuard<'static, BTreeMap<u64, AgentId>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// SIGKILLs every pane and waits (briefly) for them to be reaped. For a
/// restart's exec and the daemon's stop, like `kill_all_execs`: a pane's
/// child would otherwise outlive the exec as an orphan or a zombie. A
/// no-op when no pane was ever opened.
pub(crate) fn kill_all() {
    let Some(host) = HOST.get() else { return };
    let panes: Vec<AgentId> = live().values().copied().collect();
    let pids: Vec<u32> = panes.iter().filter_map(|&p| host.pid(p)).collect();
    for &pty in &panes {
        let _ = host.force_kill(pty);
    }
    // Reaped here, not only by the readers: one may be stuck handing
    // output to a connection that stopped reading, and a dead child it
    // has not reaped would be a zombie of the exec'd daemon.
    for pid in pids {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            continue;
        };
        for _ in 0..40 {
            // SAFETY: waitpid on our own child; ECHILD (-1) means its
            // reader reaped it first.
            if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let _ = host.wait_all(Duration::from_millis(200));
}

/// What a pane's reader hands its forwarder.
enum Item {
    Output(Vec<u8>),
    Exit(i32),
}

/// A pane's output sink: on its reader thread, into its queue.
struct Sink(mpsc::Sender<Item>);

impl OutputSink for Sink {
    fn on_output(&mut self, bytes: &[u8]) {
        // A gone connection drops the receiver: the bytes are dropped.
        let _ = self.0.blocking_send(Item::Output(bytes.to_vec()));
    }
    fn on_exit(&mut self, code: i32) {
        let _ = self.0.blocking_send(Item::Exit(code));
    }
}

struct Pane {
    pty: AgentId,
    /// Sends its output and `PaneClosed`.
    forwarder: JoinHandle<()>,
    /// Set by the forwarder once the pane exited and `PaneClosed` is sent.
    exited: Arc<AtomicBool>,
    /// Its input writer's queue: a write blocks while the pane does not
    /// read, which must never block the connection.
    input: std::sync::mpsc::SyncSender<Vec<u8>>,
}

/// A connection's panes, killed when it closes (dropped).
#[derive(Default)]
pub(super) struct ConnPanes {
    open: HashMap<u64, Pane>,
}

impl ConnPanes {
    /// Forgets panes that have exited (their `PaneClosed` was sent).
    /// One whose forwarder ended otherwise (the writer is gone) is kept,
    /// so the connection's end still kills it.
    fn sweep(&mut self) {
        self.open.retain(|_, p| !p.exited.load(Ordering::Acquire));
    }

    fn pane(&self, id: u64) -> Result<&Pane, String> {
        match self.open.get(&id) {
            Some(p) if !p.exited.load(Ordering::Acquire) => Ok(p),
            _ => Err(format!("no open pane {id} on this connection")),
        }
    }

    fn get(&self, id: u64) -> Result<AgentId, String> {
        self.pane(id).map(|p| p.pty)
    }
}

impl Drop for ConnPanes {
    fn drop(&mut self) {
        if self.open.is_empty() {
            return;
        }
        let ptys: Vec<(u64, AgentId)> = self
            .open
            .drain()
            .map(|(id, p)| {
                p.forwarder.abort();
                (id, p.pty)
            })
            .collect();
        for &(id, pty) in &ptys {
            info!(pane = id, "pane killed: its connection closed");
            let _ = host().kill(pty);
        }
        // Their forwarders are gone: the reaper forgets them too.
        reap_soon(ptys, true);
    }
}

/// [`reap`] on a thread of its own, off the caller's task.
fn reap_soon(ptys: Vec<(u64, AgentId)>, forget_them: bool) {
    let reaper = std::thread::Builder::new()
        .name("pane-reaper".into())
        .spawn(move || reap(ptys, forget_them));
    if let Err(e) = reaper {
        warn!(error = %e, "could not start the pane reaper");
    }
}

/// Waits up to [`KILL_GRACE`] for `ptys` (already sent SIGHUP and
/// SIGTERM) to exit and SIGKILLs the rest; with `forget_them`, then
/// removes them from the host.
fn reap(ptys: Vec<(u64, AgentId)>, forget_them: bool) {
    let host = host();
    let exited = |pty: AgentId| host.stats(pty).is_none_or(|s| s.exit_code.is_some());
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline && !ptys.iter().all(|&(_, p)| exited(p)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    for &(_, pty) in &ptys {
        if !exited(pty) {
            let _ = host.force_kill(pty);
        }
    }
    if !forget_them {
        return;
    }
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline && !ptys.iter().all(|&(_, p)| exited(p)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    for (id, pty) in ptys {
        if !exited(pty) {
            // Something outside its process group keeps the terminal
            // open (a `setsid` child): its reader never ends.
            warn!(pane = id, "a killed pane has not exited; giving up on it");
        }
        forget(id, pty);
    }
}

/// Writes pane `pty`'s queued input in order until the queue's sender
/// (the [`Pane`]) is dropped or the pane is gone.
fn input_writer(pane_id: u64, pty: AgentId, rx: std::sync::mpsc::Receiver<Vec<u8>>) {
    let writer = std::thread::Builder::new()
        .name(format!("pane-input-{pane_id}"))
        .spawn(move || {
            while let Ok(data) = rx.recv() {
                if host().write_input(pty, &data).is_err() {
                    return;
                }
            }
        });
    if let Err(e) = writer {
        warn!(pane = pane_id, error = %e, "could not start the pane's input writer");
    }
}

/// Drops an exited pane from the host and the live list.
fn forget(id: u64, pty: AgentId) {
    if host().remove(pty).is_ok() {
        live().remove(&id);
    }
}

fn size(cols: u32, rows: u32) -> (u16, u16) {
    if cols == 0 || rows == 0 {
        return DEFAULT_SIZE;
    }
    let clamp = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    (clamp(cols), clamp(rows))
}

fn ack(r: Result<(), String>) -> response::Kind {
    match r {
        Ok(()) => response::Kind::Ack(Ack {}),
        Err(e) => error(e),
    }
}

fn pane_event(kind: event::Kind) -> Frame {
    Frame::Event(Event { kind: Some(kind) })
}

impl Connection {
    /// `OpenPane` (request `id`): validated through the registry, started
    /// on the pane host, answered `PaneOpened` before any of its output.
    /// `false` once the writer is gone.
    pub(super) async fn open_pane(&mut self, id: u64, req: OpenPane) -> bool {
        self.panes.sweep();
        if self.panes.open.len() >= MAX_PER_CONNECTION {
            let e = format!("a connection may have at most {MAX_PER_CONNECTION} panes open");
            return self.respond(id, error(e)).await;
        }
        let (cols, rows) = size(req.cols, req.rows);
        let start = action::Start {
            node: self.node.clone(),
            shared: self.shared.clone(),
            caller: self.caller,
            outbox: self.outbox.clone(),
            conn: self.id.0,
        };
        let run = RunAction {
            name: req.name,
            params: req.params,
            cwd: req.cwd,
        };
        let cmd = match action::open_pane(&start, &self.actions, run).await {
            Ok(cmd) => cmd,
            Err(e) => return self.respond(id, error(e)).await,
        };
        let pane_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel(QUEUE);
        let env = self.node.login_env();
        let argv = cmd.argv.clone();
        let cwd = cmd.cwd.clone();
        let spawned = tokio::task::spawn_blocking(move || {
            let base = env.wait();
            let spec = CommandSpec {
                program: PathBuf::from(&argv[0]),
                args: argv[1..].to_vec(),
                cwd: Some(PathBuf::from(cwd)),
                env: vec![("TERM".into(), TERM.into())],
                cols,
                rows,
                nice: 0,
            };
            let pty = host().spawn_with_base_env(
                spec,
                base.as_deref().map(Vec::as_slice),
                Box::new(Sink(tx)),
            )?;
            live().insert(pane_id, pty);
            Ok::<_, std::io::Error>(pty)
        })
        .await;
        let pty = match spawned {
            Ok(Ok(pty)) => pty,
            Ok(Err(e)) => {
                let e = format!("{}: could not start {}: {e}", cmd.title, cmd.argv[0]);
                return self.respond(id, error(e)).await;
            }
            Err(e) => return self.respond(id, error(e.to_string())).await,
        };
        info!(conn = self.id.0, pane = pane_id, argv = ?cmd.argv, "pane opened");
        let opened = response::Kind::PaneOpened(PaneOpened {
            pane_id,
            title: cmd.title,
            argv: cmd.argv,
        });
        // Answered first: the forwarder starts after, so no output
        // precedes `PaneOpened`.
        let written = self.respond(id, opened).await;
        let outbox = self.outbox.clone();
        let exited = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&exited);
        let forwarder = tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                let frame = match item {
                    Item::Output(data) => {
                        pane_event(event::Kind::PaneOutput(PaneOutput { pane_id, data }))
                    }
                    Item::Exit(exit_code) => {
                        info!(pane = pane_id, exit_code, "pane exited");
                        forget(pane_id, pty);
                        // Before `PaneClosed`: a request after it finds
                        // the pane gone.
                        done.store(true, Ordering::Release);
                        let closed = PaneClosed { pane_id, exit_code };
                        let _ = outbox
                            .send(pane_event(event::Kind::PaneClosed(closed)))
                            .await;
                        return;
                    }
                };
                if outbox.send(frame).await.is_err() {
                    return;
                }
            }
        });
        let (input, queued) = std::sync::mpsc::sync_channel(INPUT_QUEUE);
        input_writer(pane_id, pty, queued);
        let pane = Pane {
            pty,
            forwarder,
            exited,
            input,
        };
        self.panes.open.insert(pane_id, pane);
        written
    }

    /// `PaneInput`: queued for the pane's input writer, so a pane that
    /// does not read never blocks the connection; refused when its queue
    /// is full.
    pub(super) fn pane_input(&mut self, req: PaneInput) -> response::Kind {
        let id = req.pane_id;
        ack(self.panes.pane(id).and_then(|p| {
            p.input.try_send(req.data).map_err(|e| match e {
                std::sync::mpsc::TrySendError::Full(_) => {
                    format!("pane {id} is not reading its input; dropped")
                }
                std::sync::mpsc::TrySendError::Disconnected(_) => {
                    format!("pane {id} no longer takes input")
                }
            })
        }))
    }

    pub(super) fn pane_resize(&mut self, req: PaneResize) -> response::Kind {
        let (cols, rows) = size(req.cols, req.rows);
        ack(self.panes.get(req.pane_id).and_then(|pty| {
            host()
                .resize(pty, cols, rows)
                .map_err(|e| format!("pane {}: {e}", req.pane_id))
        }))
    }

    /// `ClosePane`: SIGHUP and SIGTERM to its process group, SIGKILL
    /// after [`KILL_GRACE`]; its `PaneClosed` follows when it exits.
    pub(super) fn close_pane(&mut self, req: ClosePane) -> response::Kind {
        let id = req.pane_id;
        ack(self.panes.get(id).and_then(|pty| {
            info!(conn = self.id.0, pane = id, "pane closed");
            host().kill(pty).map_err(|e| format!("pane {id}: {e}"))?;
            reap_soon(vec![(id, pty)], false);
            Ok(())
        }))
    }
}

#[cfg(test)]
mod tests;
