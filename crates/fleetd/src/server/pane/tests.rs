use std::sync::Arc;
use std::time::Duration;

use fleet_node::node::Node;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ClosePane, Event, Frame, ListActions, ListAgents, OpenPane, PaneInput, PaneResize, ParamValue,
    Request, event, request, response,
};
use tokio::sync::mpsc;

use super::*;
use crate::server::tests::test_server_conn;

const MODULE: &str = r#"
schema = 1
name = "term"
version = "1"
api = "fleet:module@1"

[core]
capabilities = ["exec:sh", "ui:pane"]

[[core.actions]]
name = "term.echo"
title = "Echo"
pane = ["sh", "-c", "printf '[%s]\n' \"$1\"; exec cat", "sh", "{word}"]
params = [{ key = "word", kind = "string", required = true }]

[[core.actions]]
name = "term.stubborn"
pane = ["sh", "-c", "trap '' HUP TERM; echo $$; while :; do sleep 1; done"]

[[core.actions]]
name = "term.quit"
pane = ["sh", "-c", "exit 3"]
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    node: Arc<Node>,
    conn: Connection,
    rx: mpsc::Receiver<Frame>,
    /// Events read while looking for something else, oldest first.
    stash: std::collections::VecDeque<Frame>,
    _server: crate::server::Server,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

/// A user's connection to a node whose only module is [`MODULE`].
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let node = Arc::new(Node::open(dir.path()).unwrap());
    let (server, conn, rx) = test_server_conn(Arc::clone(&node));
    let package =
        fleet_module::package::parse(MODULE, &[fleet_module::package::LOCAL_NODE]).unwrap();
    let module = Arc::new(fleet_module::package::ManifestModule::new(package));
    server.shared.actions.preset(vec![module]);
    Fixture {
        _dir: dir,
        node,
        conn,
        rx,
        stash: Default::default(),
        _server: server,
    }
}

async fn call(f: &mut Fixture, id: u64, kind: request::Kind) -> response::Kind {
    assert!(
        f.conn
            .handle(Request {
                id,
                kind: Some(kind)
            })
            .await
    );
    let r = async {
        loop {
            match f.rx.recv().await {
                Some(Frame::Response(r)) => return r,
                Some(other) => f.stash.push_back(other),
                None => panic!("the outbox closed"),
            }
        }
    };
    let r = tokio::time::timeout(Duration::from_secs(10), r)
        .await
        .expect("no response");
    assert_eq!(r.id, id);
    r.kind.unwrap()
}

fn open_req(name: &str, word: Option<&str>) -> request::Kind {
    request::Kind::OpenPane(Box::new(OpenPane {
        name: name.into(),
        params: word
            .map(|w| {
                (
                    "word".to_string(),
                    ParamValue {
                        value: Some(Value::String(w.into())),
                    },
                )
            })
            .into_iter()
            .collect(),
        cwd: "/".into(),
        cols: 100,
        rows: 30,
    }))
}

async fn open(f: &mut Fixture, id: u64, name: &str, word: Option<&str>) -> u64 {
    match call(f, id, open_req(name, word)).await {
        response::Kind::PaneOpened(o) => o.pane_id,
        other => panic!("{other:?}"),
    }
}

/// The pane's events until `until` holds for the output so far (or it
/// closes): its output, and its exit code if it closed. Other frames are
/// kept for later reads.
async fn read_pane(
    f: &mut Fixture,
    pane: u64,
    until: impl Fn(&str) -> bool,
) -> (String, Option<i32>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let read = async {
        loop {
            let frame = match f.stash.pop_front() {
                Some(frame) => frame,
                None => match f.rx.recv().await {
                    Some(frame) => frame,
                    None => panic!("the outbox closed"),
                },
            };
            match frame {
                Frame::Event(Event {
                    kind: Some(event::Kind::PaneOutput(o)),
                }) if o.pane_id == pane => {
                    out.extend_from_slice(&o.data);
                    if until(&String::from_utf8_lossy(&out)) {
                        return None;
                    }
                }
                Frame::Event(Event {
                    kind: Some(event::Kind::PaneClosed(c)),
                }) if c.pane_id == pane => return Some(c.exit_code),
                other => skipped.push(other),
            }
        }
    };
    let code = tokio::time::timeout(Duration::from_secs(10), read).await;
    // What was not this pane's goes back, in order, before the rest.
    for frame in skipped.into_iter().rev() {
        f.stash.push_front(frame);
    }
    let code =
        code.unwrap_or_else(|_| panic!("timed out; got {:?}", String::from_utf8_lossy(&out)));
    (String::from_utf8_lossy(&out).into_owned(), code)
}

fn error_text(kind: response::Kind) -> String {
    match kind {
        response::Kind::Error(e) => e.message,
        other => panic!("{other:?}"),
    }
}

/// Whether process `pid` is gone (reaped).
fn gone(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) != 0 }
}

async fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn panes_are_listed_apart_from_actions() {
    let mut f = fixture();
    let response::Kind::ActionList(l) =
        call(&mut f, 1, request::Kind::ListActions(ListActions {})).await
    else {
        panic!()
    };
    assert!(l.actions.is_empty());
    let panes: Vec<_> = l.panes.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(panes, ["term.echo", "term.stubborn", "term.quit"]);
}

#[tokio::test]
async fn opening_a_pane_runs_its_argv_in_a_terminal_and_creates_no_agent() {
    let mut f = fixture();
    let response::Kind::PaneOpened(o) =
        call(&mut f, 1, open_req("term.echo", Some("a b; c"))).await
    else {
        panic!()
    };
    assert_eq!(o.title, "Echo");
    assert_eq!(o.argv[4], "a b; c", "{:?}", o.argv);
    let pane = o.pane_id;
    let (out, _) = read_pane(&mut f, pane, |o| o.contains("[a b; c]")).await;
    assert!(out.contains("[a b; c]"), "{out:?}");

    // Not an agent: no row in the node, nothing listed.
    assert!(f.node.list().unwrap().is_empty());
    let response::Kind::Agents(list) =
        call(&mut f, 2, request::Kind::List(ListAgents::default())).await
    else {
        panic!()
    };
    assert!(list.agents.is_empty());

    // Input reaches it (cat echoes it back), and it can be resized.
    let input = request::Kind::PaneInput(PaneInput {
        pane_id: pane,
        data: b"hello\n".to_vec(),
    });
    assert!(matches!(
        call(&mut f, 3, input).await,
        response::Kind::Ack(_)
    ));
    let (out, _) = read_pane(&mut f, pane, |o| o.matches("hello").count() >= 2).await;
    assert!(out.contains("hello"), "{out:?}");
    let resize = request::Kind::PaneResize(PaneResize {
        pane_id: pane,
        cols: 120,
        rows: 40,
    });
    assert!(matches!(
        call(&mut f, 4, resize).await,
        response::Kind::Ack(_)
    ));

    // Closing it ends it with a PaneClosed.
    let close = request::Kind::ClosePane(ClosePane { pane_id: pane });
    assert!(matches!(
        call(&mut f, 5, close).await,
        response::Kind::Ack(_)
    ));
    let (_, code) = read_pane(&mut f, pane, |_| false).await;
    assert!(code.is_some());
}

#[tokio::test]
async fn a_pane_that_exits_sends_its_code_and_takes_no_more_input() {
    let mut f = fixture();
    let pane = open(&mut f, 1, "term.quit", None).await;
    let (_, code) = read_pane(&mut f, pane, |_| false).await;
    assert_eq!(code, Some(3));
    let input = request::Kind::PaneInput(PaneInput {
        pane_id: pane,
        data: b"x".to_vec(),
    });
    let e = error_text(call(&mut f, 2, input).await);
    assert!(e.contains(&format!("no open pane {pane}")), "{e}");
}

#[tokio::test]
async fn closing_the_client_kills_its_panes_even_ones_ignoring_sighup() {
    let mut f = fixture();
    let plain = open(&mut f, 1, "term.echo", Some("x")).await;
    let stubborn = open(&mut f, 2, "term.stubborn", None).await;
    read_pane(&mut f, plain, |o| o.contains("[x]")).await;
    read_pane(&mut f, stubborn, |o| o.contains('\n')).await;
    let pids: Vec<u32> = [plain, stubborn]
        .iter()
        .map(|id| host().pid(f.conn.panes.open[id].pty).unwrap())
        .collect();
    assert!(!pids.iter().any(|&p| gone(p)));
    // The connection ends: its Connection is dropped.
    let (_, other, _rx) = test_server_conn(Arc::clone(&f.node));
    let conn = std::mem::replace(&mut f.conn, other);
    drop(conn);
    wait_until(|| pids.iter().all(|&p| gone(p))).await;
    wait_until(|| !live().contains_key(&plain) && !live().contains_key(&stubborn)).await;
}

#[tokio::test]
async fn a_pane_is_refused_for_unknown_actions_bad_params_and_past_the_limit() {
    let mut f = fixture();
    let e = error_text(call(&mut f, 1, open_req("term.nope", None)).await);
    assert!(e.contains("no pane action"), "{e}");
    let e = error_text(call(&mut f, 2, open_req("term.echo", None)).await);
    assert!(e.contains("word"), "{e}");
    for i in 0..MAX_PER_CONNECTION as u64 {
        open(&mut f, 10 + i, "term.echo", Some("w")).await;
    }
    let e = error_text(call(&mut f, 3, open_req("term.echo", Some("w"))).await);
    assert!(e.contains("at most"), "{e}");
    assert!(f.node.list().unwrap().is_empty());
}

#[tokio::test]
async fn an_unknown_pane_is_an_error() {
    let mut f = fixture();
    let e = error_text(
        call(
            &mut f,
            1,
            request::Kind::ClosePane(ClosePane { pane_id: 999_999 }),
        )
        .await,
    );
    assert!(e.contains("no open pane 999999"), "{e}");
}

#[tokio::test]
async fn closing_a_pane_that_ignores_sighup_kills_it_after_the_grace() {
    let mut f = fixture();
    let pane = open(&mut f, 1, "term.stubborn", None).await;
    read_pane(&mut f, pane, |o| o.contains('\n')).await;
    let close = request::Kind::ClosePane(ClosePane { pane_id: pane });
    assert!(matches!(
        call(&mut f, 2, close).await,
        response::Kind::Ack(_)
    ));
    let (_, code) = read_pane(&mut f, pane, |_| false).await;
    assert!(code.is_some());
    wait_until(|| !live().contains_key(&pane)).await;
}

#[tokio::test]
async fn a_pane_belongs_to_the_connection_that_opened_it() {
    let mut f = fixture();
    let pane = open(&mut f, 1, "term.echo", Some("x")).await;
    let (_, mut other, mut rx) = test_server_conn(Arc::clone(&f.node));
    for (id, kind) in [
        (
            1,
            request::Kind::PaneInput(PaneInput {
                pane_id: pane,
                data: b"x".to_vec(),
            }),
        ),
        (2, request::Kind::ClosePane(ClosePane { pane_id: pane })),
    ] {
        assert!(
            other
                .handle(Request {
                    id,
                    kind: Some(kind)
                })
                .await
        );
        let r = crate::server::tests::next_response(&mut rx).await;
        assert!(error_text(r.kind.unwrap()).contains("no open pane"));
    }
    read_pane(&mut f, pane, |o| o.contains("[x]")).await;
}

#[tokio::test]
async fn a_pane_that_does_not_read_input_never_blocks_its_connection() {
    let mut f = fixture();
    let pane = open(&mut f, 1, "term.stubborn", None).await;
    read_pane(&mut f, pane, |o| o.contains('\n')).await;
    // Far more than a PTY's input queue holds: the writer blocks, the
    // queue fills, and input is refused rather than waited on.
    let mut refused = false;
    for id in 0..(INPUT_QUEUE as u64 + 64) {
        let input = request::Kind::PaneInput(PaneInput {
            pane_id: pane,
            data: vec![b'x'; 16 * 1024],
        });
        if let response::Kind::Error(e) = call(&mut f, 10 + id, input).await {
            assert!(e.message.contains("not reading"), "{}", e.message);
            refused = true;
            break;
        }
    }
    assert!(refused);
    // The connection still serves: closing it works.
    let close = request::Kind::ClosePane(ClosePane { pane_id: pane });
    assert!(matches!(
        call(&mut f, 2, close).await,
        response::Kind::Ack(_)
    ));
    let (_, code) = read_pane(&mut f, pane, |_| false).await;
    assert!(code.is_some());
}
