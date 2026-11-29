//! The `manages = "fleet"` reach in the node (ADR 0134, M4b spec §5):
//! listing, forgetting, messaging, broadcasting and waiting reach every
//! agent except the caller itself and the user's root shells.

use std::collections::HashSet;
use std::io;
use std::time::{Duration, Instant};

use fleet_node::mailbox::{Notice, WaitState};
use fleet_node::node::{Node, WaitSpec};
use fleet_node::scope::{Caller, FORBIDDEN_PREFIX, Reach};
use fleet_node::store::Labels;
use fleet_proto::{Broadcast, SendMessage, SpawnAgent};

fn sh(script: &str, l: &[(&str, &str)]) -> SpawnAgent {
    SpawnAgent {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        cols: 80,
        rows: 24,
        labels: l
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect::<Labels>(),
        ..Default::default()
    }
}

fn sleeper(l: &[(&str, &str)]) -> SpawnAgent {
    sh("exec sleep 600", l)
}

fn wait_exit(node: &Node, id: u64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while node.exit_code(id).is_none() {
        assert!(Instant::now() < deadline, "agent {id} did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn is_forbidden(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied && e.to_string().starts_with(FORBIDDEN_PREFIX)
}

fn to(ids: &[u64], body: &str) -> SendMessage {
    SendMessage {
        body: body.into(),
        agent_ids: ids.to_vec(),
        ..Default::default()
    }
}

/// A node with the user's root shell `shell` (labelled `project=x`), an
/// overseer `o` (a root the user started, `Fleet`) and its child `oc`, a
/// user-started agent `u` (`project=x`) and its child `uc`.
struct Fleet {
    _dir: tempfile::TempDir,
    node: Node,
    shell: u64,
    o: u64,
    oc: u64,
    u: u64,
    uc: u64,
}

impl Fleet {
    fn new() -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        let node = Node::open(dir.path()).unwrap();
        let shell = node
            .spawn(sleeper(&[("kind", "shell"), ("project", "x")]))
            .unwrap()
            .id;
        let o = node.spawn(sleeper(&[])).unwrap().id;
        node.set_reach_for_test(o, Reach::Fleet);
        let oc = node.spawn_by(Caller::Agent(o), sleeper(&[])).unwrap().id;
        let u = node.spawn(sleeper(&[("project", "x")])).unwrap().id;
        let uc = node.spawn_by(Caller::Agent(u), sleeper(&[])).unwrap().id;
        Fleet {
            _dir: dir,
            node,
            shell,
            o,
            oc,
            u,
            uc,
        }
    }

    fn seen(&self, caller: Caller) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .node
            .list_for(caller, &Labels::new())
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

#[test]
fn reach_defaults_to_descendants() {
    let f = Fleet::new();
    assert_eq!(f.node.reach(f.u).unwrap(), Reach::Descendants);
    assert_eq!(f.node.reach(f.uc).unwrap(), Reach::Descendants);
    assert_eq!(f.node.reach(999).unwrap(), Reach::Descendants);
    assert_eq!(f.node.reach(f.o).unwrap(), Reach::Fleet);
}

#[test]
fn a_fleet_agent_lists_every_agent_but_itself_and_root_shells() {
    let f = Fleet::new();
    assert_eq!(f.seen(Caller::Agent(f.o)), [f.oc, f.u, f.uc]);
    // A Descendants agent keeps the M3 scope, the overseer included.
    assert_eq!(f.seen(Caller::Agent(f.u)), [f.uc]);
    assert_eq!(f.seen(Caller::Agent(f.oc)), Vec::<u64>::new());
    // The user sees all.
    assert_eq!(f.seen(Caller::User), [f.shell, f.o, f.oc, f.u, f.uc]);
    // Exited agents too, and agents spawned since.
    f.node.kill(f.uc).unwrap();
    wait_exit(&f.node, f.uc);
    let late = f.node.spawn(sleeper(&[])).unwrap().id;
    assert_eq!(f.seen(Caller::Agent(f.o)), [f.oc, f.u, f.uc, late]);
}

#[test]
fn a_fleet_agents_forget_exited_covers_the_fleet_but_not_root_shells() {
    let f = Fleet::new();
    let theirs = f.node.spawn(sh("exit 0", &[])).unwrap().id;
    let shell = f.node.spawn(sh("exit 0", &[("kind", "shell")])).unwrap().id;
    let own_grandchild = f
        .node
        .spawn_by(Caller::Agent(f.oc), sh("exit 0", &[]))
        .unwrap()
        .id;
    for id in [theirs, shell, own_grandchild] {
        wait_exit(&f.node, id);
    }
    // A Descendants agent forgets only its subtree's: nothing here.
    let out = f
        .node
        .forget_by(Caller::Agent(f.u), &[], true, &Labels::new(), None)
        .unwrap();
    assert!(out.forgotten.is_empty(), "{:?}", out.forgotten);
    let mut out = f
        .node
        .forget_by(Caller::Agent(f.o), &[], true, &Labels::new(), None)
        .unwrap()
        .forgotten;
    out.sort_unstable();
    assert_eq!(out, [theirs, own_grandchild]);
    let left: Vec<u64> = f.node.list().unwrap().into_iter().map(|a| a.id).collect();
    assert!(left.contains(&shell), "the user's shell stays: {left:?}");
}

#[test]
fn a_fleet_agent_messages_every_agent_but_not_root_shells_or_itself() {
    let f = Fleet::new();
    let o = Caller::Agent(f.o);
    let sent = f
        .node
        .send_message(o, &to(&[f.u, f.uc, f.oc], "hi"))
        .unwrap();
    assert_eq!(sent.agent_ids, [f.u, f.uc, f.oc]);
    for id in [f.shell, f.o] {
        let e = f.node.send_message(o, &to(&[id], "no")).unwrap_err();
        assert!(is_forbidden(&e), "{id}: {e}");
        assert!(e.to_string().contains("reach"), "{e}");
    }
    // A Descendants agent still may not write to the overseer's child.
    let e = f
        .node
        .send_message(Caller::Agent(f.u), &to(&[f.oc], "no"))
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    assert!(e.to_string().contains("not a descendant"), "{e}");
}

#[test]
fn a_fleet_agents_label_broadcast_selects_within_the_reach() {
    let f = Fleet::new();
    let send = |caller, broadcast: Broadcast, sel: &[(&str, &str)]| {
        let req = SendMessage {
            body: "all".into(),
            broadcast: broadcast as i32,
            selector: sel
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            ..Default::default()
        };
        let mut ids = f.node.send_message(caller, &req).map(|s| s.agent_ids)?;
        ids.sort_unstable();
        io::Result::Ok(ids)
    };
    let o = Caller::Agent(f.o);
    // `--label`: every running agent with it, never the user's shell.
    assert_eq!(
        send(o, Broadcast::Descendants, &[("project", "x")]).unwrap(),
        [f.u, f.uc]
    );
    // `--children` and `--descendants` keep their literal meaning.
    assert_eq!(send(o, Broadcast::Children, &[]).unwrap(), [f.oc]);
    assert_eq!(send(o, Broadcast::Descendants, &[]).unwrap(), [f.oc]);
    // A Descendants agent's label broadcast stays in its subtree.
    let e = send(
        Caller::Agent(f.oc),
        Broadcast::Descendants,
        &[("project", "x")],
    )
    .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
}

fn spec(targets: Option<Vec<u64>>) -> WaitSpec {
    WaitSpec {
        targets,
        states: WaitState::ALL.into_iter().collect::<HashSet<_>>(),
    }
}

#[test]
fn a_fleet_agents_bare_wait_covers_every_agent() {
    let f = Fleet::new();
    let news = |agent| Notice::State {
        agent,
        state: WaitState::Done,
    };
    for agent in [f.u, f.uc, f.oc] {
        let m = f
            .node
            .wait_check(Caller::Agent(f.o), &spec(None), Some(&news(agent)))
            .unwrap();
        assert_eq!(m.len(), 1, "{agent}: {m:?}");
        assert_eq!(m[0].agent, Some(agent));
    }
    for agent in [f.shell, f.o] {
        let m = f
            .node
            .wait_check(Caller::Agent(f.o), &spec(None), Some(&news(agent)))
            .unwrap();
        assert!(m.is_empty(), "{agent}: {m:?}");
    }
    // A Descendants agent's bare wait is still its subtree.
    let m = f
        .node
        .wait_check(Caller::Agent(f.u), &spec(None), Some(&news(f.oc)))
        .unwrap();
    assert!(m.is_empty(), "{m:?}");
    // What a timeout prints: the reach.
    let mut targets: Vec<u64> = f
        .node
        .wait_targets(Caller::Agent(f.o), &spec(None))
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect();
    targets.sort_unstable();
    assert_eq!(targets, [f.oc, f.u, f.uc]);
}
