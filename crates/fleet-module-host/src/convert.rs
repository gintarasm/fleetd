//! Between the WIT types the guest sees and `fleet_module`'s and
//! `fleet_proto`'s, and the `host` imports, each a job on the call's
//! checked host.

use std::collections::HashMap;

use fleet_module::{
    ActionCall, ActionError, ActionOutcome, Caller, DirListing, EntryKind, ExecOutput, ExecRequest,
    FileData, Labels, ListDirRequest, Params, ReadFileRequest,
};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::view::Kind;
use fleet_proto::{
    ActionData, ActionDone, ActionRefused, ActionSpawned, AgentInfo, DiffView, FileDiff, Forgotten,
    Hunk, ParamValue, RunAction, SpawnAgent, StringList, StringMap, TableRow, TableView, TextView,
    View,
};

use crate::wasm::State;
use crate::wasm::bindings::fleet::module::{host, types as wit};

// ---- params ----

fn pairs(map: &HashMap<String, String>) -> wit::Labels {
    let mut v: Vec<_> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    v.sort();
    v
}

fn value_to_wit(v: &ParamValue) -> Option<wit::Value> {
    Some(match v.value.as_ref()? {
        Value::String(s) => wit::Value::Str(s.clone()),
        Value::Bool(b) => wit::Value::Flag(*b),
        Value::Int(i) => wit::Value::Int(*i),
        Value::List(l) => wit::Value::Items(l.items.clone()),
        Value::Map(m) => wit::Value::Pairs(pairs(&m.entries)),
    })
}

fn value_from_wit(v: wit::Value) -> ParamValue {
    let value = match v {
        wit::Value::Str(s) => Value::String(s),
        wit::Value::Flag(b) => Value::Bool(b),
        wit::Value::Int(i) => Value::Int(i),
        wit::Value::Items(items) => Value::List(StringList { items }),
        wit::Value::Pairs(p) => Value::Map(StringMap {
            entries: p.into_iter().collect(),
        }),
    };
    ParamValue { value: Some(value) }
}

fn params_to_wit(params: Params) -> Vec<wit::Param> {
    params
        .into_inner()
        .into_iter()
        .filter_map(|(key, v)| {
            Some(wit::Param {
                value: value_to_wit(&v)?,
                key,
            })
        })
        .collect()
}

fn params_from_wit(params: Vec<wit::Param>) -> HashMap<String, ParamValue> {
    params
        .into_iter()
        .map(|p| (p.key, value_from_wit(p.value)))
        .collect()
}

/// A validated call as the guest gets it.
pub fn call(call: &ActionCall, caller: Caller) -> wit::Call {
    wit::Call {
        action: call.action.clone(),
        params: params_to_wit(call.params.clone()),
        cwd: call.cwd.clone(),
        caller: match caller {
            Caller::User => wit::Caller::User,
            Caller::Agent(a) => wit::Caller::Agent(a),
        },
    }
}

// ---- errors ----

fn error_to_wit(e: ActionError) -> wit::Error {
    match e {
        ActionError::Forbidden(m) => wit::Error::Forbidden(m),
        ActionError::Invalid(m) => wit::Error::Invalid(m),
        ActionError::Failed(m) | ActionError::Fault(m) => wit::Error::Failed(m),
        ActionError::Cancelled => wit::Error::Cancelled,
    }
}

pub fn error_from_wit(e: wit::Error) -> ActionError {
    match e {
        wit::Error::Forbidden(m) => ActionError::Forbidden(m),
        wit::Error::Invalid(m) => ActionError::Invalid(m),
        wit::Error::Failed(m) => ActionError::Failed(m),
        wit::Error::Cancelled => ActionError::Cancelled,
    }
}

// ---- agents ----

fn agent_to_wit(a: AgentInfo) -> wit::Agent {
    use fleet_proto::AgentState as S;
    let state = match a.state() {
        S::Unspecified => wit::AgentState::Unspecified,
        S::Running => wit::AgentState::Running,
        S::Exited => wit::AgentState::Exited,
        S::Lost => wit::AgentState::Lost,
    };
    wit::Agent {
        id: a.id,
        state,
        program: a.program,
        args: a.args,
        cwd: a.cwd,
        exit_code: a.exit_code,
        created_unix_ms: a.created_unix_ms,
        labels: pairs(&a.labels),
    }
}

fn agent_from_wit(a: wit::Agent) -> AgentInfo {
    use fleet_proto::AgentState as S;
    let state = match a.state {
        wit::AgentState::Unspecified => S::Unspecified,
        wit::AgentState::Running => S::Running,
        wit::AgentState::Exited => S::Exited,
        wit::AgentState::Lost => S::Lost,
    };
    AgentInfo {
        id: a.id,
        program: a.program,
        args: a.args,
        cwd: a.cwd,
        state: state as i32,
        exit_code: a.exit_code,
        created_unix_ms: a.created_unix_ms,
        labels: a.labels.into_iter().collect(),
        ..Default::default()
    }
}

// ---- views and outcomes ----

fn status_to_wit(s: i32) -> wit::FileStatus {
    match s {
        1 => wit::FileStatus::Added,
        2 => wit::FileStatus::Modified,
        3 => wit::FileStatus::Deleted,
        4 => wit::FileStatus::Renamed,
        5 => wit::FileStatus::Copied,
        6 => wit::FileStatus::TypeChanged,
        _ => wit::FileStatus::Unspecified,
    }
}

fn status_from_wit(s: wit::FileStatus) -> i32 {
    match s {
        wit::FileStatus::Unspecified => 0,
        wit::FileStatus::Added => 1,
        wit::FileStatus::Modified => 2,
        wit::FileStatus::Deleted => 3,
        wit::FileStatus::Renamed => 4,
        wit::FileStatus::Copied => 5,
        wit::FileStatus::TypeChanged => 6,
    }
}

fn view_to_wit(v: View) -> Option<wit::View> {
    Some(match v.kind? {
        Kind::Text(t) => wit::View::Text(wit::TextView {
            title: t.title,
            text: t.text,
        }),
        Kind::Table(t) => wit::View::Table(wit::TableView {
            title: t.title,
            columns: t.columns,
            rows: t
                .rows
                .into_iter()
                .map(|r| wit::TableRow {
                    cells: r.cells,
                    agent_id: r.agent_id,
                    path: r.path,
                })
                .collect(),
        }),
        Kind::Diff(d) => wit::View::Diff(wit::DiffView {
            title: d.title,
            from_label: d.from_label,
            to_label: d.to_label,
            files_changed: d.files_changed,
            additions: d.additions,
            deletions: d.deletions,
            truncated: d.truncated,
            files: d
                .files
                .into_iter()
                .map(|f| wit::FileDiff {
                    status: status_to_wit(f.status),
                    old_path: f.old_path,
                    new_path: f.new_path,
                    binary: f.binary,
                    additions: f.additions,
                    deletions: f.deletions,
                    hunks_omitted: f.hunks_omitted,
                    old_mode: f.old_mode,
                    new_mode: f.new_mode,
                    hunks: f
                        .hunks
                        .into_iter()
                        .map(|h| wit::Hunk {
                            old_start: h.old_start,
                            old_lines: h.old_lines,
                            new_start: h.new_start,
                            new_lines: h.new_lines,
                            header: h.header,
                            body: h.body,
                        })
                        .collect(),
                })
                .collect(),
        }),
    })
}

fn view_from_wit(v: wit::View) -> View {
    let kind = match v {
        wit::View::Text(t) => Kind::Text(TextView {
            title: t.title,
            text: t.text,
        }),
        wit::View::Table(t) => Kind::Table(TableView {
            title: t.title,
            columns: t.columns,
            rows: t
                .rows
                .into_iter()
                .map(|r| TableRow {
                    cells: r.cells,
                    agent_id: r.agent_id,
                    path: r.path,
                })
                .collect(),
        }),
        wit::View::Diff(d) => Kind::Diff(DiffView {
            title: d.title,
            from_label: d.from_label,
            to_label: d.to_label,
            files_changed: d.files_changed,
            additions: d.additions,
            deletions: d.deletions,
            truncated: d.truncated,
            files: d
                .files
                .into_iter()
                .map(|f| FileDiff {
                    status: status_from_wit(f.status),
                    old_path: f.old_path,
                    new_path: f.new_path,
                    binary: f.binary,
                    additions: f.additions,
                    deletions: f.deletions,
                    hunks_omitted: f.hunks_omitted,
                    old_mode: f.old_mode,
                    new_mode: f.new_mode,
                    hunks: f
                        .hunks
                        .into_iter()
                        .map(|h| Hunk {
                            old_start: h.old_start,
                            old_lines: h.old_lines,
                            new_start: h.new_start,
                            new_lines: h.new_lines,
                            header: h.header,
                            body: h.body,
                        })
                        .collect(),
                })
                .collect(),
        }),
    };
    View { kind: Some(kind) }
}

pub fn outcome_from_wit(o: wit::Outcome) -> ActionOutcome {
    match o {
        wit::Outcome::Done(message) => Outcome::Done(ActionDone { message }),
        wit::Outcome::Data(json) => Outcome::Data(ActionData { json }),
        wit::Outcome::View(v) => Outcome::View(view_from_wit(v)),
        wit::Outcome::Refused(r) => Outcome::Refused(ActionRefused {
            reason: r.reason,
            retry: params_from_wit(r.retry),
        }),
        wit::Outcome::Spawned(s) => Outcome::Spawned(Box::new(ActionSpawned {
            agent: Some(agent_from_wit(s.agent)),
            message: s.message,
        })),
    }
}

/// Another action's outcome, for the guest that called it. A view of a
/// kind this WIT does not know is an error (none exists yet).
fn outcome_to_wit(o: ActionOutcome) -> Result<wit::Outcome, wit::Error> {
    let unknown = || wit::Error::Failed("the action returned a view this module API lacks".into());
    Ok(match o {
        Outcome::Done(d) => wit::Outcome::Done(d.message),
        Outcome::Data(d) => wit::Outcome::Data(d.json),
        Outcome::View(v) => wit::Outcome::View(view_to_wit(v).ok_or_else(unknown)?),
        Outcome::Refused(r) => wit::Outcome::Refused(wit::Refused {
            reason: r.reason,
            retry: r
                .retry
                .into_iter()
                .filter_map(|(key, v)| {
                    Some(wit::Param {
                        value: value_to_wit(&v)?,
                        key,
                    })
                })
                .collect(),
        }),
        Outcome::Spawned(s) => wit::Outcome::Spawned(wit::Spawned {
            agent: agent_to_wit(s.agent.unwrap_or_default()),
            message: s.message,
        }),
    })
}

// ---- host imports ----

fn labels_from_wit(l: wit::Labels) -> Labels {
    l.into_iter().collect()
}

fn exec_output_to_wit(o: ExecOutput) -> wit::ExecOutput {
    wit::ExecOutput {
        exit_code: o.exit_code,
        stdout: o.stdout,
        stderr: o.stderr,
        timed_out: o.timed_out,
        stdout_truncated: o.stdout_truncated,
        stderr_truncated: o.stderr_truncated,
    }
}

fn file_to_wit(f: FileData) -> wit::FileData {
    wit::FileData {
        data: f.data,
        size: f.size,
        mtime_unix_ms: f.mtime_unix_ms,
        eof: f.eof,
    }
}

fn listing_to_wit(l: DirListing) -> wit::DirListing {
    wit::DirListing {
        truncated: l.truncated,
        entries: l
            .entries
            .into_iter()
            .map(|e| wit::DirEntry {
                kind: match e.kind {
                    EntryKind::File => wit::EntryKind::File,
                    EntryKind::Dir => wit::EntryKind::Dir,
                    EntryKind::Symlink => wit::EntryKind::Symlink,
                    EntryKind::Other => wit::EntryKind::Other,
                },
                name: e.name,
                size: e.size,
                mtime_unix_ms: e.mtime_unix_ms,
            })
            .collect(),
    }
}

/// A host call's answer for the guest: a job that did not run (the call
/// is ending) is a cancel; the host's own error is the guest's.
fn answer<T, U>(
    r: Result<Result<T, ActionError>, wit::Error>,
    f: impl FnOnce(T) -> U,
) -> Result<U, wit::Error> {
    r?.map(f).map_err(error_to_wit)
}

impl wit::Host for State {}

impl host::Host for State {
    async fn exec(&mut self, req: wit::ExecRequest) -> Result<wit::ExecOutput, wit::Error> {
        let req = ExecRequest {
            argv: req.argv,
            cwd: req.cwd,
            env: labels_from_wit(req.env),
            clear_env: req.clear_env,
            stdin: req.stdin,
            timeout_ms: req.timeout_ms,
            max_output: req.max_output,
        };
        answer(self.ask(move |h| h.exec(req)).await, exec_output_to_wit)
    }

    async fn read_file(
        &mut self,
        path: String,
        offset: u64,
        max_bytes: u64,
    ) -> Result<wit::FileData, wit::Error> {
        let req = ReadFileRequest {
            path,
            offset,
            max_bytes,
        };
        answer(self.ask(move |h| h.read_file(req)).await, file_to_wit)
    }

    async fn list_dir(
        &mut self,
        path: String,
        max_entries: u32,
    ) -> Result<wit::DirListing, wit::Error> {
        let req = ListDirRequest { path, max_entries };
        answer(self.ask(move |h| h.list_dir(req)).await, listing_to_wit)
    }

    async fn spawn(&mut self, req: wit::SpawnRequest) -> Result<wit::Agent, wit::Error> {
        let req = SpawnAgent {
            program: req.program,
            args: req.args,
            cwd: req.cwd,
            env: labels_from_wit(req.env),
            labels: labels_from_wit(req.labels),
            ..Default::default()
        };
        let agent = self
            .ask(move |h| h.spawn(req))
            .await?
            .map_err(error_to_wit)?;
        self.spawned.push(agent.clone());
        Ok(agent_to_wit(agent))
    }

    async fn check_spawn(&mut self) -> Result<(), wit::Error> {
        answer(self.ask(|h| h.check_spawn()).await, |()| ())
    }

    async fn list_agents(&mut self, selector: wit::Labels) -> Result<Vec<wit::Agent>, wit::Error> {
        let selector = labels_from_wit(selector);
        answer(self.ask(move |h| h.list_agents(selector)).await, |a| {
            a.into_iter().map(agent_to_wit).collect()
        })
    }

    async fn running_agents(&mut self) -> Result<Vec<wit::Agent>, wit::Error> {
        answer(self.ask(|h| h.running_agents()).await, |a| {
            a.into_iter().map(agent_to_wit).collect()
        })
    }

    async fn set_labels(
        &mut self,
        agent: u64,
        set: wit::Labels,
        remove: Vec<String>,
    ) -> Result<(), wit::Error> {
        let set = labels_from_wit(set);
        answer(
            self.ask(move |h| h.set_labels(agent, set, remove)).await,
            |()| (),
        )
    }

    async fn forget(&mut self, ids: Vec<u64>) -> Result<wit::Forgotten, wit::Error> {
        answer(self.ask(move |h| h.forget(ids)).await, |f: Forgotten| {
            wit::Forgotten {
                ids: f.ids,
                refused: f.refused,
            }
        })
    }

    async fn settings(&mut self) -> Result<Vec<wit::Param>, wit::Error> {
        answer(self.ask(|h| h.settings()).await, params_to_wit)
    }

    async fn storage_get(&mut self, key: String) -> Result<Option<Vec<u8>>, wit::Error> {
        let r = self
            .ask(move |h| Box::pin(async move { h.storage().get(&key).await }))
            .await;
        answer(r, |v| v)
    }

    async fn storage_put(&mut self, key: String, value: Vec<u8>) -> Result<(), wit::Error> {
        let r = self
            .ask(move |h| Box::pin(async move { h.storage().put(&key, value).await }))
            .await;
        answer(r, |()| ())
    }

    async fn storage_delete(&mut self, key: String) -> Result<bool, wit::Error> {
        let r = self
            .ask(move |h| Box::pin(async move { h.storage().delete(&key).await }))
            .await;
        answer(r, |b| b)
    }

    async fn storage_keys(&mut self, prefix: String) -> Result<Vec<String>, wit::Error> {
        let r = self
            .ask(move |h| Box::pin(async move { h.storage().keys(&prefix).await }))
            .await;
        answer(r, |k| k)
    }

    async fn notify(&mut self, title: String, body: String) -> Result<(), wit::Error> {
        answer(self.ask(move |h| h.notify(title, body)).await, |()| ())
    }

    async fn message(&mut self, agent: u64, text: String) -> Result<(), wit::Error> {
        answer(self.ask(move |h| h.message(agent, text)).await, |()| ())
    }

    async fn run_action(
        &mut self,
        name: String,
        params: Vec<wit::Param>,
        cwd: String,
    ) -> Result<wit::Outcome, wit::Error> {
        let req = RunAction {
            name,
            params: params_from_wit(params),
            cwd,
        };
        self.ask(move |h| h.run_action(req))
            .await?
            .map_err(error_to_wit)
            .and_then(outcome_to_wit)
    }
}
