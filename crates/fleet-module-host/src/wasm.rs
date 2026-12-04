//! A WASM component as a [`Module`] (ADR 0183).
//!
//! Each call gets a fresh [`Store`] and instance, capped at
//! [`Limits::memory_bytes`] and [`Limits::call_timeout`]. The guest's host
//! calls do not touch the host directly: they are sent, as jobs, to a
//! loop that runs next to the guest in the call's own future and owns the
//! borrowed, checked `&dyn Host`. So the store holds nothing borrowed, and
//! a guest's host call is the same checked call a built-in makes.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fleet_module::package::{ActionRun, Code, ManifestModule, Package};
use fleet_module::{
    ActionCall, ActionError, ActionOutcome, BoxFuture, Host, Manifest, Module, PaneCommand,
};
use fleet_proto::action_result::Outcome;
use fleet_proto::{ActionSpec, AgentInfo, ParamSpec};
use tokio::sync::{OnceCell, mpsc, oneshot};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Store, UpdateDeadline};

use crate::budget::{Budget, OVER_MEMORY};
use crate::convert;
use crate::engine::{engine, ticking};
use crate::slots::Slots;

pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/fleet-module-core.wit",
        world: "core",
        imports: { default: async },
        exports: { default: async },
    });
}

use bindings::fleet::module::types as wit;

/// What one module may use per call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most linear memory (and table space) an instance may grow to.
    pub memory_bytes: usize,
    /// How long one call may take once it has a call slot, host calls
    /// included; also how long it may wait for a slot.
    pub call_timeout: Duration,
    /// The most calls of the module that run at once (ADR 0183 §10,
    /// ADR 0196); another waits for a slot.
    pub max_calls: usize,
}

impl Default for Limits {
    /// 64 MiB (spec §6), 10 minutes (a node's default `exec` timeout,
    /// so an action waiting on one is not cut short) and 4 calls at once
    /// (ADR 0180 §5).
    fn default() -> Self {
        Limits {
            memory_bytes: 64 << 20,
            call_timeout: Duration::from_secs(600),
            max_calls: 4,
        }
    }
}

/// A job the guest's host call sends to the call's loop.
pub(crate) type Job = Box<dyn for<'h> FnOnce(&'h dyn Host) -> BoxFuture<'h, ()> + Send>;

/// A call's store data.
pub(crate) struct State {
    jobs: mpsc::UnboundedSender<Job>,
    budget: Budget,
    /// The agents this call's `spawn` host calls started, as the host
    /// returned them: the only ones a `spawned` outcome may name.
    pub(crate) spawned: Vec<AgentInfo>,
}

impl State {
    pub(crate) fn new(jobs: mpsc::UnboundedSender<Job>, budget: Budget) -> State {
        State {
            jobs,
            budget,
            spawned: Vec::new(),
        }
    }

    /// Runs `f` on the call's host and waits for its answer.
    pub(crate) async fn ask<T: Send + 'static>(
        &self,
        f: impl for<'h> FnOnce(&'h dyn Host) -> BoxFuture<'h, T> + Send + 'static,
    ) -> Result<T, wit::Error> {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |host| {
            Box::pin(async move {
                let _ = tx.send(f(host).await);
            })
        });
        let gone = || wit::Error::Cancelled;
        self.jobs.send(job).map_err(|_| gone())?;
        rx.await.map_err(|_| gone())
    }
}

type Pre = bindings::CorePre<State>;

/// A package's core part that is a WASM component. Its `run` and `pane`
/// actions are the package's [`ManifestModule`]'s; every other action is
/// the component's.
pub struct WasmModule {
    manifest_part: ManifestModule,
    wasm_path: String,
    wasm: Arc<[u8]>,
    limits: Limits,
    /// Compiled on the first call; a failure to compile or link is kept
    /// (and reported by every call) until the module is rebuilt.
    pre: OnceCell<Result<Pre, String>>,
    slots: Slots,
}

impl WasmModule {
    /// `package`'s core part with `wasm`, the bytes of its component.
    /// Nothing is compiled yet. `Err` when the package has no `wasm`.
    pub fn new(package: Package, wasm: Vec<u8>, limits: Limits) -> Result<WasmModule, String> {
        let Code::Wasm(path) = &package.core.code else {
            return Err(format!("module {}: [core] names no wasm", package.name));
        };
        Ok(WasmModule {
            wasm_path: path.clone(),
            manifest_part: ManifestModule::new(package),
            wasm: wasm.into(),
            limits,
            pre: OnceCell::new(),
            slots: Slots::new(limits.max_calls),
        })
    }

    /// [`WasmModule::new`] with the component read from the package folder
    /// `dir`. The file must be a regular file (not a symlink).
    pub fn load(dir: &Path, package: Package, limits: Limits) -> Result<WasmModule, String> {
        let Code::Wasm(path) = &package.core.code else {
            return Err(format!("module {}: [core] names no wasm", package.name));
        };
        let file = dir.join(path);
        let read = || -> std::io::Result<Vec<u8>> {
            let meta = std::fs::symlink_metadata(&file)?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::other("not a regular file"));
            }
            std::fs::read(&file)
        };
        let wasm =
            read().map_err(|e| format!("module {}: {}: {e}", package.name, file.display()))?;
        WasmModule::new(package, wasm, limits)
    }

    pub fn package(&self) -> &Package {
        self.manifest_part.package()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    fn is_manifest_action(&self, short: &str) -> bool {
        let name = format!("{}.{short}", self.package().name);
        self.package()
            .core
            .actions
            .iter()
            .any(|a| a.spec.name == name && a.run.is_some())
    }

    /// Compiles the component now instead of on the first call (whose
    /// deadline a compile counts against).
    pub async fn prepare(&self) -> Result<(), ActionError> {
        self.pre().await.map(|_| ())
    }

    /// The compiled component, compiled on the blocking pool on first use.
    /// A compile cut short (the runtime shutting down) is not kept.
    async fn pre(&self) -> Result<&Pre, ActionError> {
        let id = self.package().name.clone();
        let path = self.wasm_path.clone();
        let wasm = Arc::clone(&self.wasm);
        let pre = self
            .pre
            .get_or_try_init(|| async move {
                let compiled = match tokio::task::spawn_blocking(move || compile(&wasm)).await {
                    Ok(compiled) => compiled,
                    Err(e) if e.is_panic() => Err("the compiler panicked".into()),
                    Err(_) => {
                        return Err(ActionError::failed(format!(
                            "module {id}: cancelled while compiling"
                        )));
                    }
                };
                Ok(compiled.map_err(|e| format!("module {id}: cannot load {path}: {e}")))
            })
            .await?;
        pre.as_ref().map_err(|e| ActionError::failed(e.clone()))
    }

    /// How many calls hold one of its call slots.
    pub fn calls_running(&self) -> usize {
        self.slots.busy()
    }

    async fn run_guest(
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
        // The first call's compile counts against its deadline.
        let pre = tokio::time::timeout_at(deadline.into(), self.pre())
            .await
            .map_err(|_| timed_out())??;
        let engine = engine().map_err(ActionError::failed)?;
        let wit_call = convert::call(&call, host.caller());

        let (jobs, mut queue) = mpsc::unbounded_channel::<Job>();
        let mut store = Store::new(
            engine,
            State::new(jobs, Budget::new(self.limits.memory_bytes)),
        );
        store.limiter(|s| &mut s.budget);
        // Every tick: give the runtime its thread back, or stop a guest
        // past its deadline.
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(move |_| {
            if Instant::now() >= deadline {
                Err(wasmtime::Trap::Interrupt.into())
            } else {
                Ok(UpdateDeadline::Yield(1))
            }
        });
        let _ticking = ticking(engine).map_err(ActionError::failed)?;

        let guest = async {
            let instance = pre.instantiate_async(&mut store).await?;
            instance.call_run(&mut store, &wit_call).await
        };
        let serve = async {
            while let Some(job) = queue.recv().await {
                job(host).await;
            }
            // The store (holding the sender) outlives the guest future.
            std::future::pending::<()>().await;
        };
        let raced = async {
            tokio::select! {
                biased;
                r = guest => r,
                () = serve => unreachable!("serve never ends"),
            }
        };
        let outcome = match tokio::time::timeout_at(deadline.into(), raced).await {
            Err(_) => return Err(timed_out()),
            Ok(Err(_)) if Instant::now() >= deadline => return Err(timed_out()),
            Ok(Err(trap)) => {
                return Err(ActionError::fault(format!(
                    "module {id}: {name} faulted: {}",
                    fault(&trap)
                )));
            }
            Ok(Ok(Err(e))) => return Err(convert::error_from_wit(e)),
            Ok(Ok(Ok(outcome))) => convert::outcome_from_wit(outcome),
        };
        trust_spawned(outcome, &store.data().spawned, &name)
    }
}

/// A `spawned` outcome names an agent the guest says it started; clients
/// attach to it. Only an agent this call's `spawn` returned is believed,
/// and it is reported as the host returned it, not as the guest wrote it.
pub(crate) fn trust_spawned(
    outcome: ActionOutcome,
    spawned: &[AgentInfo],
    name: &str,
) -> Result<ActionOutcome, ActionError> {
    let Outcome::Spawned(mut s) = outcome else {
        return Ok(outcome);
    };
    let id = s.agent.as_ref().map_or(0, |a| a.id);
    let Some(real) = spawned.iter().find(|a| a.id == id) else {
        return Err(ActionError::failed(format!(
            "{name} returned agent {id}, which it did not spawn"
        )));
    };
    s.agent = Some(real.clone());
    Ok(Outcome::Spawned(s))
}

/// A trap's reason, with the memory cap named when growing hit it.
fn fault(e: &wasmtime::Error) -> String {
    let text = format!("{e:#}");
    if text.contains(OVER_MEMORY) {
        format!("it went {text}")
    } else {
        text
    }
}

pub(crate) fn show_duration(d: Duration) -> String {
    if d.as_millis().is_multiple_of(1000) {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

/// Compiles `wasm` and links it against the host imports only.
fn compile(wasm: &[u8]) -> Result<Pre, String> {
    let engine = engine()?;
    let component = Component::new(engine, wasm).map_err(|e| format!("{e:#}"))?;
    let mut linker = Linker::<State>::new(engine);
    bindings::Core::add_to_linker::<_, HasSelf<State>>(&mut linker, |s| s)
        .map_err(|e| format!("{e:#}"))?;
    let pre = linker
        .instantiate_pre(&component)
        .map_err(|e| format!("{e:#}"))?;
    Pre::new(pre).map_err(|e| format!("{e:#}"))
}

impl Module for WasmModule {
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

    fn panes(&self) -> Vec<ActionSpec> {
        self.manifest_part.panes()
    }

    fn pane(&self, call: &ActionCall) -> Result<PaneCommand, ActionError> {
        self.manifest_part.pane(call)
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
            self.run_guest(host, call, deadline).await
        })
    }
}
