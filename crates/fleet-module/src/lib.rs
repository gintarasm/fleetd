//! Modules (ADR 0025, 0090, 0092): named actions with parameter schemas
//! that every client calls the same way, through `ListActions` and
//! `RunAction`.
//!
//! This crate is the line the M5 WASM plugin host keeps: a module is an
//! `impl` [`Module`], and [`Host`] is what it may call, shaped like the
//! future `module` WIT world's imports. `fleetd` owns the [`Registry`]
//! and the `Host` that reaches the node; this crate knows nothing of the
//! node. Everything a module may do is checked here, for built-ins too:
//! its [`Manifest`]'s capabilities ([`checked`]), and every call's params
//! against the action's schema and the caller's scope ([`params`]).

pub mod builtin;
pub mod checked;
pub mod error;
pub mod events;
#[cfg(test)]
mod fake;
pub mod git_worktree;
pub mod host;
pub mod manifest;
pub mod package;
pub mod params;
pub mod projects;
pub mod registry;
pub mod settings;

pub use checked::{CancelFlag, Checked};
pub use error::ActionError;
pub use host::{
    BoxFuture, Caller, DirEntry, DirListing, EntryKind, ExecOutput, ExecRequest, FileData, Host,
    HostResult, Labels, ListDirRequest, ReadFileRequest, Storage,
};
pub use manifest::{Capability, Manifest};
pub use params::{Params, validate};
pub use registry::{
    ActionCall, ActionOutcome, Clock, FAULT_WINDOW, Faults, Live, MAX_FAULTS, Module, ModuleInfo,
    PaneCommand, Registry, SpawnContext, SpawnPlace, SystemClock,
};
