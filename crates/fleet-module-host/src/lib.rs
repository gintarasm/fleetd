//! Hosts for modules' code (ADR 0180, 0183, 0184): a package whose
//! `[core]` names a `wasm` component runs here, on wasmtime, and one whose
//! `[core]` names a `command` runs as a process speaking the same
//! interface as JSON-RPC over stdio, each as a [`fleet_module::Module`]. The registry validates each call and hands
//! the module its checked host, so every host call the guest makes is
//! held to the module's capabilities, exactly as a built-in's are.
//!
//! Nothing here runs until a WASM action is called: the wasmtime
//! [`Engine`](wasmtime::Engine) is made on first use, each component is
//! compiled on its module's first call, and the epoch ticker runs only
//! while a call is in flight (spec §7: no modules called, no work).

mod budget;
mod convert;
mod engine;
mod rpc;
mod slots;
mod subprocess;
mod wasm;

pub use engine::engine_started;
pub use subprocess::SubprocessModule;
pub use wasm::{Limits, WasmModule};
