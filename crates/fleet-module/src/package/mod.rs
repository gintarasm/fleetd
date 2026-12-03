//! Module packages (ADR 0180, 0181; modules spec §3): a folder with a
//! `module.toml`, parsed and validated into a [`Package`]; a package's
//! `run` actions become a [`ManifestModule`] for the registry; [`install`]
//! copies, hashes and checks installed packages (ADR 0182). Running a
//! package's code is later slices'.
//!
//! The package's [`Core::manifest`] is the same [`crate::Manifest`] the
//! built-ins produce, and its actions are the same [`fleet_proto::ActionSpec`]s,
//! checked as the registry checks theirs.

use std::path::Path;

mod caps;
pub mod install;
mod manifest;
mod manifest_module;
#[cfg(test)]
mod tests;

pub use crate::host::Labels;
pub use crate::params::LOCAL_NODE;
pub use caps::{Piece, pieces};
pub use manifest::{
    ActionRun, Code, Core, EventKind, EventSub, Package, PackageAction, Schedule, Timer,
};
pub(crate) use manifest::{parse_builtin, toml_value};
pub use manifest_module::{ManifestModule, substitute};

/// The manifest's file name in a package folder.
pub const MANIFEST_FILE: &str = "module.toml";
/// The `schema` this build reads.
pub const SCHEMA: i64 = 1;
/// The `api` this build hosts.
pub const API: &str = "fleet:module@1";

/// Parses and validates a `module.toml`'s text. `nodes` are the node names
/// a `node` param's default may name (until M6, [`LOCAL_NODE`]). `Err`
/// names the first problem.
pub fn parse(text: &str, nodes: &[&str]) -> Result<Package, String> {
    manifest::parse(text, nodes)
}

/// Reads and validates `dir`'s `module.toml` (see [`parse`]); `Err`
/// starts with the file's path.
pub fn load(dir: &Path, nodes: &[&str]) -> Result<Package, String> {
    let path = dir.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&text, nodes).map_err(|e| format!("{}: {e}", path.display()))
}
