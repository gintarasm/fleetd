//! The modules' spawn hook in the server (ADR 0144): before the user's
//! spawn of a root agent starts, the modules with `stamp:` capabilities
//! may add labels (the projects module its `project`). fleetd calls it on
//! every spawn path: `Spawn` (attached too), `SpawnRole` and a module's
//! spawn (`git-worktree.new-agent`, a worktree role). Never on a restart,
//! which keeps the agent's labels as they are. The node knows nothing of
//! it.
//!
//! It runs inside the spawn's own call on the blocking pool, so a spawn
//! takes no extra hop: the registry (built on first use), the hooks'
//! storage reads (which the node answers at once; the projects module
//! caches its list), and only if a hook asks, the cwd's real path and its
//! git facts (read from files, never by running `git`). It never fails a
//! spawn: a hook that fails, panics or waits adds nothing, and labels the
//! node would refuse are dropped.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use fleet_module::{ActionError, BoxFuture, HostResult, Labels, SpawnContext, SpawnPlace, Storage};
use fleet_node::node::{
    MAX_LABEL_KEY_BYTES, MAX_LABEL_VALUE_BYTES, MAX_LABELS, Node, RESERVED_LABEL_PREFIX,
};
use fleet_node::scope::{Caller, PARENT_LABEL};
use fleet_proto::SpawnAgent;
use tracing::warn;

use super::Shared;

/// A module's storage read straight from the node, for its spawn hook:
/// every call is answered at once (the hook gets it read-only).
struct NodeReads<'a> {
    node: &'a Node,
    module: String,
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
        let got = self.node.kv_get(&self.module, key);
        ready(got.map_err(|e| ActionError::failed(e.to_string())))
    }
    fn put<'a>(&'a self, _key: &'a str, _value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        read_only()
    }
    fn delete<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        read_only()
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        let got = self.node.kv_keys(&self.module, prefix);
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

/// Where a spawn starts on this host, found only when a hook asks.
struct HostPlace {
    /// As requested; empty: the daemon's working directory, as the node
    /// starts it.
    cwd: String,
}

impl SpawnPlace for HostPlace {
    fn cwd(&self) -> String {
        let dir = if self.cwd.is_empty() {
            std::env::current_dir().unwrap_or_default()
        } else {
            Path::new(&self.cwd).to_path_buf()
        };
        // Folders are stored as real paths: compare the cwd's.
        let real = std::fs::canonicalize(&dir).unwrap_or(dir);
        real.to_string_lossy().into_owned()
    }

    fn main_checkout(&self, cwd: &str) -> String {
        fleet_node::git::read_git(Path::new(cwd))
            .map(|g| g.main_checkout)
            .unwrap_or_default()
    }
}

/// `add` without what the node would refuse in a spawn with `labels`: a
/// bad key, a value over its limit, or a key past [`MAX_LABELS`]. Keys go
/// in name order, so which one is dropped does not depend on hashing.
fn within_limits(labels: &Labels, add: Labels) -> Labels {
    let mut add: Vec<_> = add.into_iter().collect();
    add.sort();
    let mut out = Labels::new();
    for (k, v) in add {
        let fits = !k.is_empty()
            && k.len() <= MAX_LABEL_KEY_BYTES
            && !k.starts_with(RESERVED_LABEL_PREFIX)
            && v.len() <= MAX_LABEL_VALUE_BYTES
            && !labels.contains_key(&k)
            && labels.len() + out.len() < MAX_LABELS;
        if fits {
            out.insert(k, v);
        } else {
            warn!(key = %k, "a stamped label would not fit the spawn: dropped");
        }
    }
    out
}

/// The labels the modules' spawn hooks add to `caller`'s spawn of an
/// agent with `labels` in `cwd` (empty: the daemon's working directory).
/// Only for the user's spawn of a root agent: an agent's child (any
/// caller but the user, or `fleet.parent` among the labels) inherits its
/// parent's labels instead. Never fails: a hook that fails, panics or does
/// not answer at once is logged and adds nothing, and labels the node
/// would refuse are dropped. Blocking: call it on the blocking pool.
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
    let loaded = shared.actions.loaded(node);
    let Ok(registry) = &loaded.registry else {
        return Labels::new();
    };
    if !registry.stamps(labels) {
        return Labels::new();
    }
    let spawn = SpawnContext::new(
        labels.clone(),
        Box::new(HostPlace {
            cwd: cwd.to_owned(),
        }),
    );
    let ran = catch_unwind(AssertUnwindSafe(|| {
        at_once(registry.spawn_labels(
            &spawn,
            |w| NodeReads {
                node,
                module: w.id.clone(),
            },
            |module, e| warn!(module, error = %e, "a spawn hook failed"),
        ))
    }));
    match ran {
        Ok(Some(add)) => within_limits(labels, add),
        Ok(None) => {
            warn!("a spawn hook did not answer at once: nothing stamped");
            Labels::new()
        }
        Err(_) => {
            warn!("a spawn hook panicked: nothing stamped");
            Labels::new()
        }
    }
}

/// [`labels_for`] added to `spawn`'s labels.
pub(super) fn stamp(shared: &Shared, node: &Node, caller: Caller, spawn: &mut SpawnAgent) {
    let add = labels_for(shared, node, caller, &spawn.cwd, &spawn.labels);
    spawn.labels.extend(add);
}

#[cfg(test)]
mod tests;
