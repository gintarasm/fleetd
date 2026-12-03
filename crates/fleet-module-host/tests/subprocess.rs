//! The subprocess host (ADR 0184) against `tests/fixtures/subprocess/core.py`,
//! a Python script speaking the core interface as JSON-RPC over stdio,
//! through the registry: validated calls, the checked host, limits.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use fleet_module::package::{self, LOCAL_NODE};
use fleet_module::{ActionError, Caller, Registry};
use fleet_module_host::{Limits, SubprocessModule};
use fleet_proto::ParamValue;
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::view::Kind;
use fleet_proto::{StringList, StringMap, TextView, View};

fn dir() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/subprocess"
    ))
}

fn manifest(caps: &[&str]) -> String {
    let caps: Vec<String> = caps.iter().map(|c| format!("{c:?}")).collect();
    let actions = [
        "try-exec",
        "message",
        "storage",
        "forge",
        "hog",
        "sleep",
        "pid",
        "env",
        "fail",
        "garbage",
        "bad-outcome",
        "exit",
        "flood",
        "orphan",
    ]
    .iter()
    .map(|a| {
        let params = match *a {
            "try-exec" => "params = [{ key = \"program\", kind = \"string\", required = true }]\n",
            "message" => "params = [{ key = \"agent\", kind = \"int\", required = true }]\n",
            _ => "",
        };
        format!(
            "[[core.actions]]\nname = \"script.{a}\"\ncallers = [\"user\", \"agents\"]\n{params}\n"
        )
    })
    .collect::<String>();
    format!(
        r#"
schema = 1
name = "script"
version = "0.1.0"
api = "fleet:module@1"

[core]
command = ["./core.py"]
capabilities = [{}]

[[core.actions]]
name = "script.echo"
callers = ["user", "agents"]
params = [
  {{ key = "s", kind = "string" }},
  {{ key = "b", kind = "bool" }},
  {{ key = "n", kind = "int" }},
  {{ key = "argv", kind = "argv" }},
  {{ key = "labels", kind = "labels" }},
]

{actions}"#,
        caps.join(", ")
    )
}

fn script(caps: &[&str], limits: Limits) -> Arc<SubprocessModule> {
    let package = package::parse(&manifest(caps), &[LOCAL_NODE]).unwrap();
    Arc::new(SubprocessModule::new(package, dir(), limits).unwrap())
}

fn registry_with(module: &Arc<SubprocessModule>) -> Registry {
    Registry::new(vec![Arc::clone(module) as Arc<dyn fleet_module::Module>]).unwrap()
}

fn faulted(r: &Result<Outcome, ActionError>, needles: &[&str]) {
    match r {
        Err(ActionError::Fault(m)) => {
            for n in needles {
                assert!(m.contains(n), "{m:?} lacks {n:?}");
            }
        }
        other => panic!("not a fault: {other:?}"),
    }
}

/// Failed without a fault of its code (not counted toward auto-disable).
fn failed(r: &Result<Outcome, ActionError>, needles: &[&str]) {
    match r {
        Err(ActionError::Failed(m)) => {
            for n in needles {
                assert!(m.contains(n), "{m:?} lacks {n:?}");
            }
        }
        other => panic!("not a plain failure: {other:?}"),
    }
}

fn no_params() -> HashMap<String, ParamValue> {
    HashMap::new()
}

#[tokio::test]
async fn a_script_module_answers_actions_and_run() {
    let module = script(&[], Limits::default());
    // Its actions come from the manifest: nothing is started for them.
    let names: Vec<String> = fleet_module::Module::actions(&*module)
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert!(names.contains(&"script.echo".to_string()), "{names:?}");
    assert_eq!(module.pid(), None, "started before its first call");

    let reg = registry_with(&module);
    let host = TestHost::new(Caller::Agent(3));
    let params: HashMap<String, ParamValue> = [
        ("s", string("a b;c")),
        (
            "b",
            ParamValue {
                value: Some(Value::Bool(true)),
            },
        ),
        (
            "n",
            ParamValue {
                value: Some(Value::Int(-42)),
            },
        ),
        (
            "argv",
            ParamValue {
                value: Some(Value::List(StringList {
                    items: vec!["git".into(), "log".into()],
                })),
            },
        ),
        (
            "labels",
            ParamValue {
                value: Some(Value::Map(StringMap {
                    entries: [("team".to_string(), "infra".to_string())].into(),
                })),
            },
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let out = run(&reg, &host, "script.echo", params).await.unwrap();
    let Outcome::View(View {
        kind: Some(Kind::Text(TextView { title, text })),
    }) = out
    else {
        panic!("not a text view: {out:?}");
    };
    assert_eq!(title, "echo");
    let seen: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        seen,
        serde_json::json!({
            "caller": {"agent": 3},
            "cwd": "/work",
            "params": {
                "argv": {"items": ["git", "log"]},
                "b": {"flag": true},
                "labels": {"pairs": [["team", "infra"]]},
                "n": {"int": -42},
                "s": {"str": "a b;c"},
            },
        })
    );
    // One process serves every call.
    let pid = module.pid().expect("running after a call");
    let again = run(&reg, &host, "script.pid", no_params()).await;
    assert_eq!(again, done(&pid.to_string()));
    // An error reply is the call's error.
    assert_eq!(
        run(&reg, &host, "script.fail", no_params()).await,
        Err(ActionError::Failed("it broke".into()))
    );
}

#[tokio::test]
async fn the_child_gets_a_small_environment() {
    let module = script(&[], Limits::default());
    let reg = registry_with(&module);
    let host = TestHost::new(Caller::User);
    let Ok(Outcome::Done(d)) = run(&reg, &host, "script.env", no_params()).await else {
        panic!()
    };
    let names: Vec<&str> = d.message.split(' ').collect();
    assert!(names.contains(&"FLEET_MODULE"), "{names:?}");
    assert!(names.contains(&"PATH"), "{names:?}");
    // cargo runs tests with CARGO_* set: none reaches the child.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(
        !names.iter().any(|n| n.starts_with("CARGO")),
        "fleetd's environment leaked into the child: {names:?}"
    );
}

#[tokio::test]
async fn a_host_call_it_lacks_the_capability_for_is_refused() {
    let host = TestHost::new(Caller::User);
    let program = |p: &str| [("program".to_string(), string(p))].into();
    let module = script(&["exec:echo"], Limits::default());
    let reg = registry_with(&module);
    // The child gets the refusal as an error reply and carries on.
    let out = run(&reg, &host, "script.try-exec", program("sh"))
        .await
        .unwrap();
    let Outcome::Done(d) = out else {
        panic!("{out:?}")
    };
    assert!(
        d.message.starts_with("guest saw forbidden: ") && d.message.contains("exec:sh"),
        "{d:?}"
    );
    assert_eq!(
        run(&reg, &host, "script.try-exec", program("echo")).await,
        done("ran: out")
    );
    assert_eq!(host.calls(), ["exec echo"]);
}

#[tokio::test]
async fn message_and_storage_need_their_capabilities() {
    let host = TestHost::new(Caller::User);
    let agent = || {
        [(
            "agent".to_string(),
            ParamValue {
                value: Some(Value::Int(7)),
            },
        )]
        .into()
    };
    let reg = registry_with(&script(&[], Limits::default()));
    let r = run(&reg, &host, "script.message", agent()).await;
    assert!(
        matches!(&r, Err(ActionError::Forbidden(m)) if m.contains("message")),
        "{r:?}"
    );
    let r = run(&reg, &host, "script.storage", no_params()).await;
    assert!(
        matches!(&r, Err(ActionError::Forbidden(m)) if m.contains("storage:own")),
        "{r:?}"
    );
    assert!(host.calls().is_empty());

    let reg = registry_with(&script(&["message", "storage:own"], Limits::default()));
    assert_eq!(
        run(&reg, &host, "script.message", agent()).await,
        done("sent")
    );
    assert_eq!(
        run(&reg, &host, "script.storage", no_params()).await,
        done("v1")
    );
    assert_eq!(host.calls(), ["message 7: hi from core.py"]);
}

#[tokio::test]
async fn a_spawned_outcome_must_name_an_agent_the_call_spawned() {
    let host = TestHost::new(Caller::User);
    let reg = registry_with(&script(&["spawn"], Limits::default()));
    let r = run(&reg, &host, "script.forge", no_params()).await;
    failed(&r, &["agent 99", "did not spawn"]);
}

#[tokio::test]
async fn a_child_allocating_past_the_cap_dies_and_the_call_faults() {
    let host = TestHost::new(Caller::User);
    // The default cap is 64 MiB; the script wants 256.
    let module = script(&[], Limits::default());
    let reg = registry_with(&module);
    let started = Instant::now();
    let r = run(&reg, &host, "script.hog", no_params()).await;
    faulted(&r, &["module script", "script.hog faulted"]);
    // macOS has no rlimit for it: fleetd measured it and stopped it. On
    // Linux the allocation fails under RLIMIT_DATA and the script dies.
    #[cfg(target_os = "macos")]
    faulted(&r, &["over the module's memory cap (64 MiB)"]);
    #[cfg(target_os = "linux")]
    faulted(&r, &["MemoryError"]);
    // It died of the cap, not of the script's 10 s hold.
    assert!(started.elapsed() < Duration::from_secs(8));
    // The next call starts it again.
    assert_eq!(
        run(&reg, &host, "script.fail", no_params()).await,
        Err(ActionError::Failed("it broke".into()))
    );
}

#[tokio::test]
async fn a_malformed_message_is_a_fault_not_a_panic() {
    let host = TestHost::new(Caller::User);
    let module = script(&[], Limits::default());
    let reg = registry_with(&module);
    let r = run(&reg, &host, "script.garbage", no_params()).await;
    faulted(&r, &["script.garbage faulted", "malformed"]);
    // A well-formed reply that is not an outcome fails that call.
    let r = run(&reg, &host, "script.bad-outcome", no_params()).await;
    faulted(&r, &["script.bad-outcome faulted", "outcome"]);
    // And the module still works.
    assert!(matches!(
        run(&reg, &host, "script.pid", no_params()).await,
        Ok(Outcome::Done(_))
    ));
}

#[tokio::test]
async fn killing_the_child_mid_call_fails_that_call_only() {
    let host = TestHost::new(Caller::User);
    let module = script(&[], Limits::default());
    let reg = registry_with(&module);
    let Ok(Outcome::Done(first)) = run(&reg, &host, "script.pid", no_params()).await else {
        panic!()
    };
    let pid: i32 = first.message.parse().unwrap();
    let call = run(&reg, &host, "script.sleep", no_params());
    let kill = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
    };
    let (r, ()) = tokio::join!(call, kill);
    faulted(&r, &["script.sleep faulted", "signal 9"]);
    // The next call gets a new process.
    let Ok(Outcome::Done(second)) = run(&reg, &host, "script.pid", no_params()).await else {
        panic!()
    };
    assert_ne!(second.message, first.message);
}

#[tokio::test]
async fn a_crash_is_reported_with_its_stderr_and_restarted() {
    let host = TestHost::new(Caller::User);
    let reg = registry_with(&script(&[], Limits::default()));
    let r = run(&reg, &host, "script.exit", no_params()).await;
    faulted(&r, &["exited with code 3", "exiting on purpose"]);
    assert!(matches!(
        run(&reg, &host, "script.pid", no_params()).await,
        Ok(Outcome::Done(_))
    ));
}

#[tokio::test]
async fn a_call_past_its_timeout_fails_and_the_module_recovers() {
    let limits = Limits {
        call_timeout: Duration::from_millis(500),
        ..Limits::default()
    };
    let host = TestHost::new(Caller::User);
    let module = script(&[], limits);
    let reg = registry_with(&module);
    let started = Instant::now();
    let r = run(&reg, &host, "script.sleep", no_params()).await;
    faulted(&r, &["script.sleep timed out after 500ms"]);
    assert!(started.elapsed() < Duration::from_secs(3));
    // The stuck process was stopped: the next call is answered at once.
    assert!(matches!(
        run(&reg, &host, "script.pid", no_params()).await,
        Ok(Outcome::Done(_))
    ));
}

#[tokio::test]
async fn a_program_that_cannot_start_fails_naming_the_module() {
    let text = manifest(&[]).replace("./core.py", "./missing");
    let package = package::parse(&text, &[LOCAL_NODE]).unwrap();
    let module = Arc::new(SubprocessModule::new(package, dir(), Limits::default()).unwrap());
    let reg = registry_with(&module);
    let host = TestHost::new(Caller::User);
    let r = run(&reg, &host, "script.pid", no_params()).await;
    failed(&r, &["module script", "cannot start ./missing"]);
}

#[test]
fn only_a_command_package_makes_a_subprocess_module() {
    let wasm = package::parse(&common::manifest(&[]), &[LOCAL_NODE]).unwrap();
    let Err(e) = SubprocessModule::new(wasm, dir(), Limits::default()) else {
        panic!()
    };
    assert!(e.contains("command"), "{e}");
}

#[tokio::test]
async fn dropping_the_module_stops_its_process() {
    let module = script(&[], Limits::default());
    let reg = registry_with(&module);
    let host = TestHost::new(Caller::User);
    let Ok(Outcome::Done(d)) = run(&reg, &host, "script.pid", no_params()).await else {
        panic!()
    };
    let pid: i32 = d.message.parse().unwrap();
    drop(reg);
    drop(module);
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let until = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(), "process {pid} outlived its module");
}

#[tokio::test]
async fn a_process_flooding_host_requests_is_stopped() {
    let host = TestHost::new(Caller::User);
    let reg = registry_with(&script(&[], Limits::default()));
    let started = Instant::now();
    let r = run(&reg, &host, "script.flood", no_params()).await;
    faulted(&r, &["script.flood faulted", "without waiting"]);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(
        run(&reg, &host, "script.pid", no_params()).await,
        Ok(Outcome::Done(_))
    ));
}

#[tokio::test]
async fn what_the_process_started_dies_with_it() {
    let host = TestHost::new(Caller::User);
    let reg = registry_with(&script(&[], Limits::default()));
    let Ok(Outcome::Done(d)) = run(&reg, &host, "script.orphan", no_params()).await else {
        panic!()
    };
    let helper = d.message;
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &helper])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let until = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(), "helper {helper} outlived the module's process");
}

/// ADR 0183 §10, ADR 0196: with four calls stuck in the process, a fifth
/// is not sent to it (it would be failed with them when the stuck process
/// is stopped) but waits for a slot, and then runs on a fresh process.
#[tokio::test]
async fn the_fifth_concurrent_call_waits_for_a_slot() {
    let limits = Limits {
        call_timeout: Duration::from_secs(2),
        ..Limits::default()
    };
    let host = Arc::new(TestHost::new(Caller::User));
    let module = script(&[], limits);
    let reg = Arc::new(registry_with(&module));
    let call = |name: &'static str| {
        let (reg, host) = (Arc::clone(&reg), Arc::clone(&host));
        tokio::spawn(async move { run(&reg, &host, name, no_params()).await })
    };
    let stuck: Vec<_> = (0..4).map(|_| call("script.sleep")).collect();
    let deadline = Instant::now() + Duration::from_secs(1);
    while module.calls_running() < 4 {
        assert!(Instant::now() < deadline, "four calls running");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Its slot wait ends a second past their deadline: room to start a
    // new process.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let first_pid = module.pid().expect("the stuck calls' process runs");
    let fifth = call("script.pid");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!fifth.is_finished(), "the fifth call waits");
    assert_eq!(module.calls_running(), 4);
    // One stop, one fault: the call that timed out first; the others on
    // the same process fail plainly.
    let mut faults = 0;
    for s in stuck {
        match s.await.unwrap() {
            Err(ActionError::Fault(m)) => {
                assert!(m.contains("timed out after 2s"), "{m}");
                faults += 1;
            }
            Err(ActionError::Failed(m)) => assert!(m.contains("was stopped"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
    assert!(faults >= 1, "the stop is a fault");
    let r = fifth.await.unwrap();
    let Ok(Outcome::Done(d)) = r else {
        panic!("the fifth call did not run: {r:?}")
    };
    assert_ne!(
        d.message.parse::<u32>().unwrap(),
        first_pid,
        "a fresh process"
    );
}

/// ADR 0196 §1: a process that dies with two calls on it is one fault,
/// not two: the other call fails plainly.
#[tokio::test]
async fn one_death_with_two_calls_in_flight_is_one_fault() {
    let host = Arc::new(TestHost::new(Caller::User));
    let module = script(&[], Limits::default());
    let reg = Arc::new(registry_with(&module));
    let call = |name: &'static str| {
        let (reg, host) = (Arc::clone(&reg), Arc::clone(&host));
        tokio::spawn(async move { run(&reg, &host, name, no_params()).await })
    };
    let calls = [call("script.sleep"), call("script.sleep")];
    let deadline = Instant::now() + Duration::from_secs(5);
    let pid = loop {
        if let Some(pid) = module.pid()
            && module.calls_running() == 2
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "two calls on one process");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    // Both requests are written before it dies.
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    let mut kinds = Vec::new();
    for c in calls {
        match c.await.unwrap() {
            Err(ActionError::Fault(_)) => kinds.push("fault"),
            Err(ActionError::Failed(_)) => kinds.push("failed"),
            other => panic!("{other:?}"),
        }
    }
    kinds.sort();
    assert_eq!(kinds, ["failed", "fault"]);
}
