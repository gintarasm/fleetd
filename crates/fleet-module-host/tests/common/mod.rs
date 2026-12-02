//! A recording [`Host`], the fixture package and a registry around it.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use fleet_module::package::{self, LOCAL_NODE};
use fleet_module::{
    ActionError, ActionOutcome, BoxFuture, Caller, CancelFlag, DirListing, ExecOutput, ExecRequest,
    FileData, Host, HostResult, Labels, ListDirRequest, Params, ReadFileRequest, Registry, Storage,
};
use fleet_module_host::{Limits, WasmModule};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionDone, AgentInfo, AgentState, Forgotten, ParamValue, RunAction, SpawnAgent,
};

pub const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fixture.wasm");

pub fn fixture_wasm() -> Vec<u8> {
    std::fs::read(FIXTURE).expect("tests/fixtures/fixture.wasm (rebuild with build.sh)")
}

/// The fixture's `module.toml` with `caps` as its capabilities, and
/// `exec:date` for its manifest-only `date` action.
pub fn manifest(caps: &[&str]) -> String {
    let mut caps: Vec<String> = caps.iter().map(|c| format!("{c:?}")).collect();
    if !caps.iter().any(|c| c == "\"exec:date\"") {
        caps.push("\"exec:date\"".into());
    }
    format!(
        r#"
schema = 1
name = "fixture"
version = "0.1.0"
api = "fleet:module@1"

[core]
wasm = "fixture.wasm"
capabilities = [{}]

[[core.actions]]
name = "fixture.echo"
callers = ["user", "agents"]
params = [
  {{ key = "s", kind = "string" }},
  {{ key = "b", kind = "bool" }},
  {{ key = "n", kind = "int" }},
  {{ key = "d", kind = "duration", default = "30s" }},
  {{ key = "argv", kind = "argv" }},
  {{ key = "labels", kind = "labels" }},
  {{ key = "who", kind = "agent" }},
]

[[core.actions]]
name = "fixture.outcome"
params = [{{ key = "kind", kind = "string", required = true }}]

[[core.actions]]
name = "fixture.call"
params = [{{ key = "target", kind = "string", required = true }}]

[[core.actions]]
name = "fixture.notify"

[[core.actions]]
name = "fixture.message"
params = [{{ key = "agent", kind = "int", required = true }}]

[[core.actions]]
name = "fixture.try-exec"
params = [{{ key = "program", kind = "string", required = true }}]

[[core.actions]]
name = "fixture.storage"

[[core.actions]]
name = "fixture.forge"

[[core.actions]]
name = "fixture.spawn"

[[core.actions]]
name = "fixture.spin"

[[core.actions]]
name = "fixture.hog"

[[core.actions]]
name = "fixture.date"
run = ["date"]
"#,
        caps.join(", ")
    )
}

pub fn fixture(caps: &[&str], limits: Limits) -> WasmModule {
    let package = package::parse(&manifest(caps), &[LOCAL_NODE]).unwrap();
    WasmModule::new(package, fixture_wasm(), limits).unwrap()
}

pub fn registry(module: WasmModule) -> Registry {
    Registry::new(vec![Arc::new(module)]).unwrap()
}

pub fn registry_of(module: Arc<WasmModule>) -> Registry {
    Registry::new(vec![module]).unwrap()
}

/// Records every call; answers from canned data.
pub struct TestHost {
    pub caller: Caller,
    pub agents: Vec<AgentInfo>,
    pub calls: Mutex<Vec<String>>,
    pub store: MemStorage,
}

#[derive(Default)]
pub struct MemStorage(Mutex<BTreeMap<String, Vec<u8>>>);

impl TestHost {
    pub fn new(caller: Caller) -> Self {
        TestHost {
            caller,
            agents: vec![AgentInfo {
                id: 7,
                program: "claude".into(),
                state: AgentState::Running as i32,
                labels: [("name".to_string(), "seven".to_string())].into(),
                ..Default::default()
            }],
            calls: Mutex::new(Vec::new()),
            store: MemStorage::default(),
        }
    }
    fn record(&self, s: String) {
        self.calls.lock().unwrap().push(s);
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn ready<'a, T: Send + 'a>(v: T) -> BoxFuture<'a, T> {
    Box::pin(std::future::ready(v))
}

impl Host for TestHost {
    fn caller(&self) -> Caller {
        self.caller
    }
    fn exec(&self, req: ExecRequest) -> BoxFuture<'_, HostResult<ExecOutput>> {
        self.record(format!("exec {}", req.argv.join(" ")));
        if req.argv[0] == "hang" {
            return Box::pin(std::future::pending());
        }
        ready(Ok(ExecOutput {
            exit_code: Some(0),
            stdout: b"out".to_vec(),
            ..Default::default()
        }))
    }
    fn read_file(&self, req: ReadFileRequest) -> BoxFuture<'_, HostResult<FileData>> {
        self.record(format!("read {}", req.path));
        ready(Ok(FileData::default()))
    }
    fn list_dir(&self, req: ListDirRequest) -> BoxFuture<'_, HostResult<DirListing>> {
        self.record(format!("ls {}", req.path));
        ready(Ok(DirListing::default()))
    }
    fn spawn(&self, req: SpawnAgent) -> BoxFuture<'_, HostResult<AgentInfo>> {
        self.record(format!("spawn {}", req.program));
        ready(Ok(AgentInfo {
            id: 42,
            program: req.program,
            cwd: req.cwd,
            state: AgentState::Running as i32,
            ..Default::default()
        }))
    }
    fn check_spawn(&self) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    fn list_agents(&self, _selector: Labels) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        ready(Ok(self.agents.clone()))
    }
    fn running_agents(&self) -> BoxFuture<'_, HostResult<Vec<AgentInfo>>> {
        ready(Ok(self.agents.clone()))
    }
    fn set_labels(&self, _: u64, _: Labels, _: Vec<String>) -> BoxFuture<'_, HostResult<()>> {
        ready(Ok(()))
    }
    fn forget(&self, ids: Vec<u64>) -> BoxFuture<'_, HostResult<Forgotten>> {
        ready(Ok(Forgotten {
            ids,
            refused: Vec::new(),
        }))
    }
    fn settings(&self) -> BoxFuture<'_, HostResult<Params>> {
        ready(Ok(Params::default()))
    }
    fn storage(&self) -> &dyn Storage {
        &self.store
    }
    fn notify(&self, title: String, body: String) -> BoxFuture<'_, HostResult<()>> {
        self.record(format!("notify {title}: {body}"));
        ready(Ok(()))
    }
    fn message(&self, agent: u64, text: String) -> BoxFuture<'_, HostResult<()>> {
        self.record(format!("message {agent}: {text}"));
        ready(Ok(()))
    }
    fn run_action(&self, req: RunAction) -> BoxFuture<'_, HostResult<Outcome>> {
        self.record(format!("run {}", req.name));
        ready(Ok(Outcome::Done(ActionDone {
            message: format!("ran {}", req.name),
        })))
    }
}

impl Storage for MemStorage {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        ready(Ok(self.0.lock().unwrap().get(key).cloned()))
    }
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        self.0.lock().unwrap().insert(key.into(), value);
        ready(Ok(()))
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        ready(Ok(self.0.lock().unwrap().remove(key).is_some()))
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        let keys = self.0.lock().unwrap();
        ready(Ok(keys
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()))
    }
}

pub fn string(s: &str) -> ParamValue {
    ParamValue {
        value: Some(Value::String(s.into())),
    }
}

/// Runs `name` with `params` on `registry` as `host`'s caller.
pub async fn run(
    registry: &Registry,
    host: &TestHost,
    name: &str,
    params: HashMap<String, ParamValue>,
) -> Result<ActionOutcome, ActionError> {
    let req = RunAction {
        name: name.into(),
        params,
        cwd: "/work".into(),
    };
    registry.run(req, CancelFlag::default(), |_| host).await
}

pub fn done(message: &str) -> Result<ActionOutcome, ActionError> {
    Ok(Outcome::Done(ActionDone {
        message: message.into(),
    }))
}
