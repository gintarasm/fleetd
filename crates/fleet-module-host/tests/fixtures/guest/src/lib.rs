//! The `fixture` module's core part: one action per thing the host tests
//! check. Rebuild `../fixture.wasm` with `../build.sh` after a change.

// The bindings wit-bindgen generates.
#![allow(clippy::too_many_arguments)]

wit_bindgen::generate!({
    path: "../../../../../wit/fleet-module-core.wit",
    world: "core",
});

use fleet::module::host;
use fleet::module::types::{
    Agent, AgentState, Caller, ExecRequest, Param, Refused, SpawnRequest, Spawned, TableRow,
    TableView, TextView, Value, View,
};

struct Fixture;

fn str_param<'a>(call: &'a Call, key: &str) -> &'a str {
    call.params
        .iter()
        .find(|p| p.key == key)
        .and_then(|p| match &p.value {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn int_param(call: &Call, key: &str) -> i64 {
    call.params
        .iter()
        .find(|p| p.key == key)
        .and_then(|p| match &p.value {
            Value::Int(i) => Some(*i),
            _ => None,
        })
        .unwrap_or(0)
}

fn show(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("str {s}"),
        Value::Flag(b) => format!("flag {b}"),
        Value::Int(i) => format!("int {i}"),
        Value::Items(items) => format!("items {}", items.join("|")),
        Value::Pairs(pairs) => {
            let mut p: Vec<_> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            p.sort();
            format!("pairs {}", p.join(","))
        }
    }
}

fn error_text(e: &Error) -> String {
    match e {
        Error::Forbidden(m) => format!("forbidden: {m}"),
        Error::Invalid(m) => format!("invalid: {m}"),
        Error::Failed(m) => format!("failed: {m}"),
        Error::Cancelled => "cancelled".into(),
    }
}

impl Guest for Fixture {
    fn run(call: Call) -> Result<Outcome, Error> {
        match call.action.as_str() {
            // Every param, the caller and the cwd, as a table.
            "echo" => {
                let mut rows: Vec<TableRow> = call
                    .params
                    .iter()
                    .map(|p| TableRow {
                        cells: vec![p.key.clone(), show(&p.value)],
                        agent_id: None,
                        path: String::new(),
                    })
                    .collect();
                let caller = match call.caller {
                    Caller::User => "user".to_string(),
                    Caller::Agent(a) => format!("agent {a}"),
                };
                rows.push(TableRow {
                    cells: vec!["caller".into(), caller],
                    agent_id: match call.caller {
                        Caller::Agent(a) => Some(a),
                        Caller::User => None,
                    },
                    path: call.cwd.clone(),
                });
                Ok(Outcome::View(View::Table(TableView {
                    title: "echo".into(),
                    columns: vec!["key".into(), "value".into()],
                    rows,
                })))
            }
            // Each outcome kind, by `kind`.
            "outcome" => match str_param(&call, "kind") {
                "done" => Ok(Outcome::Done("all done".into())),
                "data" => Ok(Outcome::Data("{\"n\":1}".into())),
                "text" => Ok(Outcome::View(View::Text(TextView {
                    title: "t".into(),
                    text: "hello".into(),
                }))),
                "refused" => Ok(Outcome::Refused(Refused {
                    reason: "dirty".into(),
                    retry: vec![Param {
                        key: "force".into(),
                        value: Value::Flag(true),
                    }],
                })),
                "failed" => Err(Error::Failed("it broke".into())),
                other => Err(Error::Invalid(format!("no kind {other}"))),
            },
            // Another module's action, through the host.
            "call" => host::run_action(str_param(&call, "target"), &[], &call.cwd),
            "notify" => {
                host::notify("hello", "from fixture")?;
                Ok(Outcome::Done("notified".into()))
            }
            "message" => {
                let agent = int_param(&call, "agent") as u64;
                host::message(agent, "hi from fixture")?;
                Ok(Outcome::Done("sent".into()))
            }
            // A host call the guest handles itself when refused.
            "try-exec" => {
                let req = ExecRequest {
                    argv: vec![str_param(&call, "program").into()],
                    cwd: "/".into(),
                    env: Vec::new(),
                    clear_env: false,
                    stdin: None,
                    timeout_ms: 0,
                    max_output: 0,
                };
                let seen = match host::exec(&req) {
                    Ok(out) => format!("ran: {}", String::from_utf8_lossy(&out.stdout)),
                    Err(e) => format!("guest saw {}", error_text(&e)),
                };
                Ok(Outcome::Done(seen))
            }
            "storage" => {
                host::storage_put("k", b"v1")?;
                let got = host::storage_get("k")?.unwrap_or_default();
                Ok(Outcome::Done(String::from_utf8_lossy(&got).into_owned()))
            }
            // Claims an agent it never started.
            "forge" => Ok(Outcome::Spawned(Spawned {
                agent: Agent {
                    id: 99,
                    program: "forged".into(),
                    args: Vec::new(),
                    cwd: "/".into(),
                    state: AgentState::Running,
                    exit_code: None,
                    created_unix_ms: 0,
                    labels: Vec::new(),
                },
                message: "forged".into(),
            })),
            // Spawns one, then returns it with its fields scribbled over.
            "spawn" => {
                let mut agent = host::spawn(&SpawnRequest {
                    program: "claude".into(),
                    args: Vec::new(),
                    cwd: "/work".into(),
                    env: Vec::new(),
                    labels: Vec::new(),
                })?;
                agent.program = "scribbled".into();
                agent.labels = vec![("fleet.role".into(), "x".into())];
                Ok(Outcome::Spawned(Spawned {
                    agent,
                    message: "started".into(),
                }))
            }
            // Never returns.
            "spin" => {
                let mut n: u64 = 0;
                loop {
                    n = core::hint::black_box(n.wrapping_add(1));
                }
            }
            // Allocates 1 MiB at a time until it has 256 MiB.
            "hog" => {
                let mut held: Vec<Vec<u8>> = Vec::new();
                for i in 0..256u32 {
                    held.push(vec![i as u8; 1 << 20]);
                }
                Ok(Outcome::Done(format!("held {}", held.len())))
            }
            other => Err(Error::Invalid(format!("no action {other}"))),
        }
    }
}

export!(Fixture);
