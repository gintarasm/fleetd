//! What a module may call: the [`Host`] trait, shaped like the M5
//! `module` WIT world's imports, and the [`Storage`] it owns.
//!
//! Async methods return boxed futures, so `dyn Host` works (a WASM host is
//! another implementation, behind the same pointer).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use fleet_proto::action_result::Outcome;
use fleet_proto::{AgentInfo, Forgotten, RunAction, SpawnAgent};

use crate::error::ActionError;
use crate::params::Params;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type HostResult<T> = Result<T, ActionError>;
pub type Labels = HashMap<String, String>;

/// Who invoked the action (ADR 0072): the user, or an agent, whose scope
/// is its descendants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    User,
    Agent(u64),
}

/// Runs a program on the node and waits for it (M4 spec §1, `Exec`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecRequest {
    pub argv: Vec<String>,
    /// Absolute.
    pub cwd: String,
    /// Added to the node's login-shell environment (or, with `clear_env`,
    /// the whole environment).
    pub env: Labels,
    pub clear_env: bool,
    pub stdin: Option<Vec<u8>>,
    /// 0: the node's default (10 minutes).
    pub timeout_ms: u64,
    /// 0: the node's cap (15 MiB, stdout and stderr together).
    pub max_output: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// `None` when killed by a signal or the timeout.
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadFileRequest {
    /// Absolute.
    pub path: String,
    pub offset: u64,
    /// 0: the node's cap (15 MiB).
    pub max_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileData {
    pub data: Vec<u8>,
    pub size: u64,
    pub mtime_unix_ms: i64,
    pub eof: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListDirRequest {
    /// Absolute.
    pub path: String,
    /// 0: the node's cap (10,000).
    pub max_entries: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_unix_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirListing {
    pub entries: Vec<DirEntry>,
    pub truncated: bool,
}

/// What a module may call. One host serves one action call of one
/// module: it knows the caller and the module (its storage, its owned
/// label prefix). Everything acts as the caller: spawns are the caller's
/// spawns (parent, narrowed labels, quotas, approval), lists and forgets
/// stay in the caller's scope.
pub trait Host: Send + Sync {
    /// Who invoked the action.
    fn caller(&self) -> Caller;
    /// `Exec` on the node (capability `exec:<bin>`).
    fn exec(&self, req: ExecRequest) -> BoxFuture<'_, HostResult<ExecOutput>>;
    /// `ReadFile` on the node (capability `fs:read:<prefix>`).
    fn read_file(&self, req: ReadFileRequest) -> BoxFuture<'_, HostResult<FileData>>;
    /// `ListDir` on the node (capability `fs:read:<prefix>`).
    fn list_dir(&self, req: ListDirRequest) -> BoxFuture<'_, HostResult<DirListing>>;
    /// Starts an agent as the caller (capability `spawn`). Keys of the
    /// module's owned label prefix replace inherited ones (ADR 0092).
    fn spawn(&self, req: SpawnAgent) -> BoxFuture<'_, HostResult<AgentInfo>>;
    /// Whether the caller may spawn one more agent now (the quotas), as a
    /// dry run before the module makes side effects.
    fn check_spawn(&self) -> BoxFuture<'_, HostResult<()>>;
    /// The agents in the caller's scope whose labels contain `selector`.
    fn list_agents(&self, selector: Labels) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>>;
    /// Every running agent on the node, whatever the caller's scope (the
    /// user's root shells included), for safety checks only: "does anyone
    /// run inside this path?". Each has only its id, state, cwd, its `name`
    /// label and the labels of the module's owned prefix. A module must
    /// not show a caller more of them than it could list.
    fn running_agents(&self) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>>;
    /// Sets and removes labels of an agent in the caller's scope; only keys
    /// of the module's owned prefix (capability `labels:<prefix>`).
    fn set_labels(
        &self,
        agent: u64,
        set: Labels,
        remove: Vec<String>,
    ) -> BoxFuture<'_, HostResult<()>>;
    /// Forgets exited agents in the caller's scope (capability `spawn`).
    fn forget(&self, ids: Vec<u64>) -> BoxFuture<'_, HostResult<Forgotten>>;
    /// The module's own settings ([`crate::settings`]): `[modules.<name>]`
    /// in `config.toml`, checked against its `[core.settings]`, defaults
    /// filled in. Needs no capability.
    fn settings(&self) -> BoxFuture<'_, HostResult<Params>>;
    /// The module's own storage (capability `storage:own`).
    fn storage(&self) -> &dyn Storage;
    /// Shows the user a notification (capability `notify`, ADR 0183).
    /// A host that cannot refuses (the default); fleetd writes it to the
    /// user's mailbox (ADR 0189).
    fn notify(&self, title: String, body: String) -> BoxFuture<'_, HostResult<()>> {
        let _ = (title, body);
        unsupported("notify")
    }
    /// Writes `text` to the mailbox of `agent`, an agent in the caller's
    /// scope, as `fleet message` does (capability `message`, ADR 0183).
    /// [`crate::Checked`] refuses an agent [`Host::list_agents`] does not
    /// list before this is called.
    fn message(&self, agent: u64, text: String) -> BoxFuture<'_, HostResult<()>> {
        let _ = (agent, text);
        unsupported("message")
    }
    /// Runs another module's action as the caller, through `RunAction`
    /// (capability `action:<module>.<action>`, ADR 0183).
    fn run_action(&self, req: RunAction) -> BoxFuture<'_, HostResult<Outcome>> {
        let _ = req;
        unsupported("run-action")
    }
}

/// What a host without a call answers.
fn unsupported<'a, T: Send + 'a>(call: &str) -> BoxFuture<'a, HostResult<T>> {
    let e = ActionError::failed(format!("{call}: this host does not support it yet"));
    Box::pin(std::future::ready(Err(e)))
}

/// A module's key-value storage (ADR 0092: `module_kv`, 64 KiB per
/// value, 10,000 keys per module).
pub trait Storage: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>>;
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, HostResult<()>>;
    /// Whether the key was there.
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<bool>>;
    /// The keys starting with `prefix`, sorted.
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>>;
}

/// A reference to a host is a host (so the daemon can hand one out per
/// call without giving it away).
impl<H: Host + ?Sized> Host for &H {
    fn caller(&self) -> Caller {
        (**self).caller()
    }
    fn exec(&self, req: ExecRequest) -> BoxFuture<'_, HostResult<ExecOutput>> {
        (**self).exec(req)
    }
    fn read_file(&self, req: ReadFileRequest) -> BoxFuture<'_, HostResult<FileData>> {
        (**self).read_file(req)
    }
    fn list_dir(&self, req: ListDirRequest) -> BoxFuture<'_, HostResult<DirListing>> {
        (**self).list_dir(req)
    }
    fn spawn(&self, req: SpawnAgent) -> BoxFuture<'_, HostResult<AgentInfo>> {
        (**self).spawn(req)
    }
    fn check_spawn(&self) -> BoxFuture<'_, HostResult<()>> {
        (**self).check_spawn()
    }
    fn list_agents(&self, selector: Labels) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        (**self).list_agents(selector)
    }
    fn running_agents(&self) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        (**self).running_agents()
    }
    fn set_labels(
        &self,
        agent: u64,
        set: Labels,
        remove: Vec<String>,
    ) -> BoxFuture<'_, HostResult<()>> {
        (**self).set_labels(agent, set, remove)
    }
    fn forget(&self, ids: Vec<u64>) -> BoxFuture<'_, HostResult<Forgotten>> {
        (**self).forget(ids)
    }
    fn settings(&self) -> BoxFuture<'_, HostResult<Params>> {
        (**self).settings()
    }
    fn storage(&self) -> &dyn Storage {
        (**self).storage()
    }
    fn notify(&self, title: String, body: String) -> BoxFuture<'_, HostResult<()>> {
        (**self).notify(title, body)
    }
    fn message(&self, agent: u64, text: String) -> BoxFuture<'_, HostResult<()>> {
        (**self).message(agent, text)
    }
    fn run_action(&self, req: RunAction) -> BoxFuture<'_, HostResult<Outcome>> {
        (**self).run_action(req)
    }
}

/// A reference to a storage is a storage (so a host can lend one).
impl<S: Storage + ?Sized> Storage for &S {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        (**self).get(key)
    }
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        (**self).put(key, value)
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        (**self).delete(key)
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        (**self).keys(prefix)
    }
}
