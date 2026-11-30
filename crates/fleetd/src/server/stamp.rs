//! The workflows' spawn hook in the server (ADR 0144): before the user's
//! spawn of a root agent starts, the workflows with `stamp:` capabilities
//! may add labels (the projects workflow its `project`). fleetd calls it on
//! every spawn path: `Spawn` (attached too), `SpawnRole`, a workflow's
//! spawn (`git-worktree.new-agent`, a worktree role) and the user's restart
//! of an agent. The node knows nothing of it.
//!
//! It runs inside the spawn's own call on the blocking pool, so a spawn
//! takes no extra hop: the registry (built on first use), the cwd's real
//! path, its git facts (read from files, never by running `git`) and the
//! hooks' storage reads, which the node answers at once.

use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use fleet_node::node::Node;
use fleet_node::scope::{Caller, PARENT_LABEL};
use fleet_proto::SpawnAgent;
use fleet_workflow::{ActionError, BoxFuture, HostResult, Labels, SpawnContext, Storage};
use tracing::warn;

use super::Shared;

/// A workflow's storage read straight from the node, for its spawn hook:
/// every call is answered at once (the hook gets it read-only).
struct NodeReads<'a> {
    node: &'a Node,
    workflow: String,
}

fn ready<'a, T: Send + 'a>(v: HostResult<T>) -> BoxFuture<'a, HostResult<T>> {
    Box::pin(std::future::ready(v))
}

fn read_only<'a, T: Send + 'a>() -> BoxFuture<'a, HostResult<T>> {
    ready(Err(ActionError::forbidden(
        "a spawn hook only reads its storage",
    )))
}

impl Storage for NodeReads<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        let got = self.node.kv_get(&self.workflow, key);
        ready(got.map_err(|e| ActionError::failed(e.to_string())))
    }
    fn put<'a>(&'a self, _key: &'a str, _value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        read_only()
    }
    fn delete<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        read_only()
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        let got = self.node.kv_keys(&self.workflow, prefix);
        ready(got.map_err(|e| ActionError::failed(e.to_string())))
    }
}

/// `fut`'s output when it is ready at its first poll (the hooks only await
/// [`NodeReads`], which answer at once).
fn at_once<F: Future>(fut: F) -> Option<F::Output> {
    let mut fut = pin!(fut);
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

/// The labels the workflows' spawn hooks add to `caller`'s spawn of an
/// agent with `labels` in `cwd` (empty: the daemon's working directory, as
/// the node starts it). Only for the user's spawn of a root agent: an
/// agent's child (any caller but the user, or `fleet.parent` among the
/// labels, as on the restart of an agent's child) inherits its parent's
/// labels instead. Never fails: a hook that does is logged and adds
/// nothing. Blocking: call it on the blocking pool.
pub(super) fn labels_for(
    shared: &Shared,
    node: &Node,
    caller: Caller,
    cwd: &str,
    labels: &Labels,
) -> Labels {
    if caller != Caller::User || labels.contains_key(PARENT_LABEL) {
        return Labels::new();
    }
    let Ok(registry) = shared.actions.registry() else {
        return Labels::new();
    };
    if !registry.stamps(labels) {
        return Labels::new();
    }
    let dir = if cwd.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        Path::new(cwd).to_path_buf()
    };
    // Folders are stored as real paths: compare the cwd's.
    let real = std::fs::canonicalize(&dir).unwrap_or(dir);
    let main_checkout = fleet_node::git::read_git(&real)
        .map(|g| g.main_checkout)
        .unwrap_or_default();
    let spawn = SpawnContext {
        cwd: real.to_string_lossy().into_owned(),
        main_checkout,
        labels: labels.clone(),
    };
    let hooks = registry.spawn_labels(
        &spawn,
        |w| NodeReads {
            node,
            workflow: w.id.clone(),
        },
        |workflow, e| warn!(workflow, error = %e, "a spawn hook failed"),
    );
    at_once(hooks).unwrap_or_else(|| {
        warn!("a spawn hook did not answer at once");
        Labels::new()
    })
}

/// [`labels_for`] added to `spawn`'s labels.
pub(super) fn stamp(shared: &Shared, node: &Node, caller: Caller, spawn: &mut SpawnAgent) {
    let add = labels_for(shared, node, caller, &spawn.cwd, &spawn.labels);
    spawn.labels.extend(add);
}

/// [`labels_for`] the agent a restart started (`info`), set on it at once:
/// a restart keeps the old agent's labels and the node starts it itself,
/// so an unlabelled agent the user restarts gets its labels now (its
/// role's current labels were applied first, and win). The reply carries
/// them. A failure is logged; the agent keeps running.
pub(super) fn stamp_restarted(
    shared: &Shared,
    node: &Node,
    caller: Caller,
    info: &mut fleet_proto::AgentInfo,
) {
    let add = labels_for(shared, node, caller, &info.cwd, &info.labels);
    if add.is_empty() {
        return;
    }
    match node.set_labels(info.id, add.clone(), &[]) {
        Ok(()) => info.labels.extend(add),
        Err(e) => warn!(agent = info.id, error = %e, "stamping a restarted agent failed"),
    }
}

#[cfg(test)]
mod tests;
