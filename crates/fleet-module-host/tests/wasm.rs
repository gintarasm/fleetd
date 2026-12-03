//! The WASM host against the committed fixture component (ADR 0183),
//! through the registry: validated calls, the checked host, limits.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::*;
use fleet_module::package::{self, LOCAL_NODE};
use fleet_module::{ActionError, Caller, CancelFlag, Registry};
use fleet_module_host::{Limits, WasmModule};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::view::Kind;
use fleet_proto::{
    ActionData, ActionRefused, ParamValue, RunAction, StringList, StringMap, TextView, View,
};

fn is_forbidden<T: std::fmt::Debug>(r: &Result<T, ActionError>, needle: &str) -> bool {
    matches!(r, Err(ActionError::Forbidden(m)) if m.contains(needle))
}

#[tokio::test]
async fn a_wasm_action_round_trips_params_and_a_view() {
    let reg = registry(fixture(&[], Limits::default()));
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
        ("who", string("seven")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let out = run(&reg, &host, "fixture.echo", params).await.unwrap();
    let Outcome::View(View {
        kind: Some(Kind::Table(table)),
    }) = out
    else {
        panic!("not a table: {out:?}");
    };
    assert_eq!(table.title, "echo");
    assert_eq!(table.columns, ["key", "value"]);
    let rows: Vec<Vec<String>> = table.rows.iter().map(|r| r.cells.clone()).collect();
    assert_eq!(
        rows,
        [
            vec!["argv", "items git|log"],
            vec!["b", "flag true"],
            // The default, in milliseconds.
            vec!["d", "int 30000"],
            vec!["labels", "pairs team=infra"],
            vec!["n", "int -42"],
            vec!["s", "str a b;c"],
            // An agent param arrives as the agent's id.
            vec!["who", "int 7"],
            vec!["caller", "agent 3"],
        ]
    );
    let last = table.rows.last().unwrap();
    assert_eq!(last.agent_id, Some(3));
    assert_eq!(last.path, "/work");
}

#[tokio::test]
async fn every_outcome_kind_comes_back() {
    let reg = registry(fixture(&[], Limits::default()));
    let host = TestHost::new(Caller::User);
    let kind = |k: &str| [("kind".to_string(), string(k))].into();
    assert_eq!(
        run(&reg, &host, "fixture.outcome", kind("done")).await,
        done("all done")
    );
    assert_eq!(
        run(&reg, &host, "fixture.outcome", kind("data")).await,
        Ok(Outcome::Data(ActionData {
            json: "{\"n\":1}".into()
        }))
    );
    assert_eq!(
        run(&reg, &host, "fixture.outcome", kind("text")).await,
        Ok(Outcome::View(View {
            kind: Some(Kind::Text(TextView {
                title: "t".into(),
                text: "hello".into()
            }))
        }))
    );
    assert_eq!(
        run(&reg, &host, "fixture.outcome", kind("refused")).await,
        Ok(Outcome::Refused(ActionRefused {
            reason: "dirty".into(),
            retry: [(
                "force".to_string(),
                ParamValue {
                    value: Some(Value::Bool(true))
                }
            )]
            .into(),
        }))
    );
    assert_eq!(
        run(&reg, &host, "fixture.outcome", kind("failed")).await,
        Err(ActionError::Failed("it broke".into()))
    );
    // A missing required param never reaches the guest.
    assert!(matches!(
        run(&reg, &host, "fixture.outcome", HashMap::new()).await,
        Err(ActionError::Invalid(_))
    ));
}

#[tokio::test]
async fn run_action_needs_a_matching_action_capability() {
    let host = TestHost::new(Caller::User);
    let target = |t: &str| [("target".to_string(), string(t))].into();

    let reg = registry(fixture(&["action:other.ping"], Limits::default()));
    assert_eq!(
        run(&reg, &host, "fixture.call", target("other.ping")).await,
        done("ran other.ping")
    );
    let r = run(&reg, &host, "fixture.call", target("other.pong")).await;
    assert!(is_forbidden(&r, "other.pong"), "{r:?}");

    let reg = registry(fixture(&[], Limits::default()));
    let r = run(&reg, &host, "fixture.call", target("other.ping")).await;
    assert!(is_forbidden(&r, "action:other.ping"), "{r:?}");
    assert_eq!(host.calls(), ["run other.ping"]);
}

#[tokio::test]
async fn notify_and_message_need_their_capabilities() {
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

    let reg = registry(fixture(&[], Limits::default()));
    let r = run(&reg, &host, "fixture.notify", HashMap::new()).await;
    assert!(is_forbidden(&r, "notify"), "{r:?}");
    let r = run(&reg, &host, "fixture.message", agent()).await;
    assert!(is_forbidden(&r, "message"), "{r:?}");
    assert!(host.calls().is_empty());

    let reg = registry(fixture(&["notify", "message"], Limits::default()));
    assert_eq!(
        run(&reg, &host, "fixture.notify", HashMap::new()).await,
        done("notified")
    );
    assert_eq!(
        run(&reg, &host, "fixture.message", agent()).await,
        done("sent")
    );
    assert_eq!(
        host.calls(),
        ["notify hello: from fixture", "message 7: hi from fixture"]
    );
}

#[tokio::test]
async fn a_host_call_without_its_capability_is_refused_inside_the_guest() {
    let host = TestHost::new(Caller::User);
    let program = |p: &str| [("program".to_string(), string(p))].into();
    let reg = registry(fixture(&["exec:echo"], Limits::default()));
    // The guest gets the refusal as a value and carries on.
    let out = run(&reg, &host, "fixture.try-exec", program("sh"))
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
        run(&reg, &host, "fixture.try-exec", program("echo")).await,
        done("ran: out")
    );
    assert_eq!(host.calls(), ["exec echo"]);
}

#[tokio::test]
async fn storage_needs_storage_own() {
    let host = TestHost::new(Caller::User);
    let reg = registry(fixture(&[], Limits::default()));
    let r = run(&reg, &host, "fixture.storage", HashMap::new()).await;
    assert!(is_forbidden(&r, "storage:own"), "{r:?}");
    let reg = registry(fixture(&["storage:own"], Limits::default()));
    assert_eq!(
        run(&reg, &host, "fixture.storage", HashMap::new()).await,
        done("v1")
    );
}

#[tokio::test]
async fn a_manifest_run_action_of_a_wasm_package_execs_its_argv() {
    let host = TestHost::new(Caller::User);
    let reg = registry(fixture(&[], Limits::default()));
    let out = run(&reg, &host, "fixture.date", HashMap::new())
        .await
        .unwrap();
    assert!(matches!(out, Outcome::View(_)), "{out:?}");
    assert_eq!(host.calls(), ["exec date"]);
}

/// On one thread: the loop must yield, or the ticker below never runs.
#[tokio::test(flavor = "current_thread")]
async fn an_infinite_loop_hits_the_timeout_and_the_daemon_stays_responsive() {
    let limits = Limits {
        call_timeout: Duration::from_millis(300),
        ..Limits::default()
    };
    let module = Arc::new(fixture(&[], limits));
    // Compile first: a compile counts against the first call's deadline.
    module.prepare().await.unwrap();
    let reg = registry_of(Arc::clone(&module));
    let host = TestHost::new(Caller::User);

    let ticks = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&ticks);
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let started = Instant::now();
    let r = run(&reg, &host, "fixture.spin", HashMap::new()).await;
    let took = started.elapsed();
    ticker.abort();
    match &r {
        Err(ActionError::Fault(m)) => {
            assert!(m.contains("fixture.spin") && m.contains("timed out"), "{m}")
        }
        other => panic!("{other:?}"),
    }
    assert!(took < Duration::from_secs(3), "took {took:?}");
    let ticks = ticks.load(Ordering::SeqCst);
    // A guest that never yielded would leave it none at all.
    assert!(ticks >= 3, "the runtime ran only {ticks} ticks meanwhile");
    // The module still works.
    assert_eq!(
        run(
            &reg,
            &host,
            "fixture.outcome",
            [("kind".to_string(), string("done"))].into()
        )
        .await,
        done("all done")
    );
}

#[tokio::test]
async fn a_guest_allocating_past_the_cap_traps_without_harm() {
    let host = TestHost::new(Caller::User);
    // The default cap is 64 MiB; the guest wants 256.
    let reg = registry(fixture(&[], Limits::default()));
    let r = run(&reg, &host, "fixture.hog", HashMap::new()).await;
    match &r {
        Err(ActionError::Fault(m)) => {
            assert!(m.contains("fixture.hog") && m.contains("memory"), "{m}")
        }
        other => panic!("{other:?}"),
    }
    // A new call gets a fresh instance.
    assert_eq!(
        run(
            &reg,
            &host,
            "fixture.outcome",
            [("kind".to_string(), string("done"))].into()
        )
        .await,
        done("all done")
    );
    // Under a bigger cap the same action finishes.
    let roomy = Limits {
        memory_bytes: 512 << 20,
        ..Limits::default()
    };
    let reg = registry(fixture(&[], roomy));
    assert_eq!(
        run(&reg, &host, "fixture.hog", HashMap::new()).await,
        done("held 256")
    );
}

#[tokio::test]
async fn a_bad_component_fails_its_calls_naming_the_module() {
    let package =
        fleet_module::package::parse(&manifest(&[]), &[fleet_module::package::LOCAL_NODE]).unwrap();
    let module = WasmModule::new(package, b"not wasm".to_vec(), Limits::default()).unwrap();
    let reg = registry(module);
    let host = TestHost::new(Caller::User);
    let r = run(&reg, &host, "fixture.notify", HashMap::new()).await;
    match &r {
        Err(ActionError::Failed(m)) => {
            assert!(
                m.starts_with("module fixture: cannot load fixture.wasm"),
                "{m}"
            )
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_a_wasm_package_makes_a_wasm_module() {
    let text = manifest(&[]).replace("wasm = \"fixture.wasm\"\n", "");
    let text = text
        .split("[[core.actions]]\nname = \"fixture.echo\"")
        .next()
        .unwrap();
    let package = fleet_module::package::parse(text, &[fleet_module::package::LOCAL_NODE]).unwrap();
    let e = WasmModule::new(package, Vec::new(), Limits::default())
        .err()
        .unwrap();
    assert!(e.contains("fixture") && e.contains("wasm"), "{e}");
}

#[tokio::test]
async fn message_reaches_only_agents_in_the_callers_scope() {
    let host = TestHost::new(Caller::User);
    let reg = registry(fixture(&["message"], Limits::default()));
    let agent = |id: i64| {
        [(
            "agent".to_string(),
            ParamValue {
                value: Some(Value::Int(id)),
            },
        )]
        .into()
    };
    let r = run(&reg, &host, "fixture.message", agent(8)).await;
    assert!(is_forbidden(&r, "agent 8"), "{r:?}");
    assert!(host.calls().is_empty());
}

#[tokio::test]
async fn a_spawned_outcome_names_only_an_agent_the_call_spawned() {
    let host = TestHost::new(Caller::User);
    let reg = registry(fixture(&["spawn"], Limits::default()));
    let r = run(&reg, &host, "fixture.forge", HashMap::new()).await;
    match &r {
        Err(ActionError::Failed(m)) => {
            assert!(m.contains("agent 99") && m.contains("did not spawn"), "{m}")
        }
        other => panic!("{other:?}"),
    }
    // The agent is reported as the host returned it, not as the guest
    // rewrote it.
    let out = run(&reg, &host, "fixture.spawn", HashMap::new())
        .await
        .unwrap();
    let Outcome::Spawned(s) = out else {
        panic!("{out:?}")
    };
    let agent = s.agent.unwrap();
    assert_eq!((agent.id, agent.program.as_str()), (42, "claude"));
    assert!(agent.labels.is_empty());
    assert_eq!(s.message, "started");
}

#[tokio::test]
async fn a_call_waiting_in_a_host_call_times_out_too() {
    let limits = Limits {
        call_timeout: Duration::from_millis(300),
        ..Limits::default()
    };
    let host = TestHost::new(Caller::User);
    let module = Arc::new(fixture(&["exec:hang"], limits));
    module.prepare().await.unwrap();
    let reg = registry_of(module);
    let started = Instant::now();
    let r = run(
        &reg,
        &host,
        "fixture.try-exec",
        [("program".to_string(), string("hang"))].into(),
    )
    .await;
    match &r {
        Err(ActionError::Fault(m)) => assert!(m.contains("timed out after 300ms"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        run(&reg, &host, "fixture.storage", HashMap::new())
            .await
            .map(|_| ()),
        Err(ActionError::Forbidden(
            "the module did not declare the capability `storage:own`".into()
        ))
    );
}

#[tokio::test]
async fn a_component_importing_wasi_fails_naming_the_import() {
    let package =
        fleet_module::package::parse(&manifest(&[]), &[fleet_module::package::LOCAL_NODE]).unwrap();
    let wasm = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/imports-wasi.wasm"
    ))
    .unwrap();
    let reg = registry(WasmModule::new(package, wasm, Limits::default()).unwrap());
    let host = TestHost::new(Caller::User);
    let r = run(&reg, &host, "fixture.notify", HashMap::new()).await;
    match &r {
        Err(ActionError::Failed(m)) => assert!(
            m.starts_with("module fixture: cannot load fixture.wasm")
                && m.contains("wasi:cli/environment"),
            "{m}"
        ),
        other => panic!("{other:?}"),
    }
}

/// A pane action of a WASM package is the package's, like its `run` ones:
/// listed as a pane (ADR 0187), never as an action, and opened without
/// starting the component.
#[tokio::test]
async fn a_wasm_packages_pane_actions_are_listed_and_open_as_panes() {
    let text = format!(
        "{}\n[[core.actions]]\nname = \"fixture.shell\"\npane = [\"date\", \"-u\"]\n",
        common::manifest(&["ui:pane"])
    );
    let package = package::parse(&text, &[LOCAL_NODE]).unwrap();
    let module = WasmModule::new(package, fixture_wasm(), Limits::default()).unwrap();
    let reg = Registry::new(vec![Arc::new(module)]).unwrap();
    let panes: Vec<_> = reg
        .list_panes(Caller::User)
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(panes, ["fixture.shell"]);
    assert!(
        !reg.list(Caller::User)
            .iter()
            .any(|a| a.name == "fixture.shell")
    );
    let host = TestHost::new(Caller::User);
    let req = RunAction {
        name: "fixture.shell".into(),
        params: HashMap::new(),
        cwd: "/work".into(),
    };
    let pane = reg
        .open_pane(req, CancelFlag::default(), |_| &host)
        .await
        .unwrap();
    assert_eq!(pane.argv, ["date", "-u"]);
}

/// ADR 0183 §10, ADR 0196: four calls blocked in a host call hold every
/// slot; a fifth waits until one ends, and then runs.
#[tokio::test]
async fn the_fifth_concurrent_call_waits_for_a_slot() {
    let host = Arc::new(TestHost::new(Caller::User));
    let module = Arc::new(fixture(&["exec:hang"], Limits::default()));
    module.prepare().await.unwrap();
    let reg = Arc::new(registry_of(Arc::clone(&module)));
    let hang = || {
        let (reg, host) = (Arc::clone(&reg), Arc::clone(&host));
        tokio::spawn(async move {
            let params = [("program".to_string(), string("hang"))].into();
            run(&reg, &host, "fixture.try-exec", params).await
        })
    };
    let hung: Vec<_> = (0..4).map(|_| hang()).collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.calls().iter().filter(|c| *c == "exec hang").count() < 4 {
        assert!(Instant::now() < deadline, "{:?}", host.calls());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(module.calls_running(), 4);

    let fifth = {
        let (reg, host) = (Arc::clone(&reg), Arc::clone(&host));
        tokio::spawn(async move { run(&reg, &host, "fixture.echo", HashMap::new()).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!fifth.is_finished(), "the fifth call waits");
    assert_eq!(module.calls_running(), 4);

    hung[0].abort();
    let r = tokio::time::timeout(Duration::from_secs(10), fifth)
        .await
        .expect("it ran once a slot was free")
        .unwrap();
    assert!(matches!(r, Ok(Outcome::View(_))), "{r:?}");
    for h in &hung {
        h.abort();
    }
}

/// A trap is a fault (counted toward auto-disable), a guest's own error
/// is not.
#[tokio::test]
async fn traps_and_timeouts_are_faults_and_guest_errors_are_not() {
    let host = TestHost::new(Caller::User);
    let module = Arc::new(fixture(
        &[],
        Limits {
            call_timeout: Duration::from_millis(300),
            ..Limits::default()
        },
    ));
    module.prepare().await.unwrap();
    let reg = registry_of(module);
    let spin = run(&reg, &host, "fixture.spin", HashMap::new()).await;
    assert!(matches!(spin, Err(ActionError::Fault(_))), "{spin:?}");
    let params = [("kind".to_string(), string("failed"))].into();
    let failed = run(&reg, &host, "fixture.outcome", params).await;
    assert!(matches!(failed, Err(ActionError::Failed(_))), "{failed:?}");
}
