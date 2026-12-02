//! The process's one wasmtime engine, made on first use, and the epoch
//! ticker that lets a running guest be preempted (ADR 0183 §4).

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use wasmtime::{Config, Engine};

/// How often the epoch advances while a call runs: a guest yields to the
/// async runtime (and its deadline is checked) at least this often.
pub const TICK: Duration = Duration::from_millis(10);

static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();

/// Whether the engine exists yet (it does after the first WASM call).
pub fn engine_started() -> bool {
    ENGINE.get().is_some()
}

/// The engine: component model, async host calls, epoch interruption.
pub fn engine() -> Result<&'static Engine, String> {
    ENGINE
        .get_or_init(|| {
            let mut config = Config::new();
            config.wasm_component_model(true);
            config.epoch_interruption(true);
            Engine::new(&config).map_err(|e| format!("cannot start the WASM engine: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Advances the engine's epoch every [`TICK`] while at least one call
/// holds a [`Ticking`]; its thread sleeps otherwise.
struct Ticker {
    active: Mutex<usize>,
    wake: Condvar,
}

static TICKER: OnceLock<Result<&'static Ticker, String>> = OnceLock::new();

fn ticker(engine: &'static Engine) -> Result<&'static Ticker, String> {
    TICKER
        .get_or_init(|| {
            let t: &'static Ticker = Box::leak(Box::new(Ticker {
                active: Mutex::new(0),
                wake: Condvar::new(),
            }));
            std::thread::Builder::new()
                .name("fleet-wasm-epoch".into())
                .spawn(move || {
                    loop {
                        let mut active = t.active.lock().unwrap_or_else(|p| p.into_inner());
                        while *active == 0 {
                            active = t.wake.wait(active).unwrap_or_else(|p| p.into_inner());
                        }
                        drop(active);
                        std::thread::sleep(TICK);
                        engine.increment_epoch();
                    }
                })
                .map_err(|e| format!("cannot start the WASM epoch thread: {e}"))?;
            Ok(t)
        })
        .clone()
}

/// Keeps the epoch advancing while it lives (one per call in flight).
pub struct Ticking(&'static Ticker);

pub fn ticking(engine: &'static Engine) -> Result<Ticking, String> {
    let t = ticker(engine)?;
    let mut active = t.active.lock().unwrap_or_else(|p| p.into_inner());
    *active += 1;
    t.wake.notify_one();
    Ok(Ticking(t))
}

impl Drop for Ticking {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(|p| p.into_inner());
        *active -= 1;
    }
}
