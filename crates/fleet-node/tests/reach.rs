//! The `manages = "fleet"` reach in the node (ADR 0134, M4b spec §5):
//! listing, forgetting, messaging by id and waiting reach every agent
//! except the caller itself and the user's root shells; broadcasts stay in
//! the caller's subtree.

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use fleet_node::mailbox::{Notice, WaitState};
use fleet_node::node::{Node, WaitSpec};
use fleet_node::roles::{self, Ask, Context, RealFs};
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
fn a_fleet_agents_broadcast_stays_in_its_subtree() {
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
    // A selector only narrows: `--label` reaches no agent outside D(o).
    for b in [Broadcast::Descendants, Broadcast::Children] {
        let e = send(o, b, &[("project", "x")]).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{b:?}: {e}");
    }
    assert_eq!(send(o, Broadcast::Children, &[]).unwrap(), [f.oc]);
    assert_eq!(send(o, Broadcast::Descendants, &[]).unwrap(), [f.oc]);
    // By id, it writes to them.
    let sent = f.node.send_message(o, &to(&[f.u, f.uc], "hi")).unwrap();
    assert_eq!(sent.agent_ids, [f.u, f.uc]);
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

// ---- `manages = "project"` (ADR 0142) -------------------------------------

const LEAD: &str = "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n\
                    spawnable_by = [\"user\", \"lead\"]\nmanages = \"project\"\n";

/// Spawns user role `lead` (`manages = "project"`) as `caller`, with
/// `labels` added to what the role sets.
fn spawn_lead(node: &Node, caller: Caller, labels: &[(&str, &str)]) -> io::Result<u64> {
    let ctx = Context {
        state_dir: node.state_dir(),
        lookup_dir: None,
        program_dirs: &[],
        modules: Ok(&[]),
    };
    let role = roles::resolve(&RealFs, &ctx, "lead").expect("the role resolves");
    let ask = Ask {
        from_dir: std::env::temp_dir().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let b = roles::build(&role, &ask, Path::new("/home"), &[], 1).unwrap();
    let mut req = SpawnAgent {
        program: b.program,
        args: b.args,
        cwd: b.cwd,
        env: b.env.into_iter().collect(),
        labels: b.labels.into_iter().collect::<Labels>(),
        ..Default::default()
    };
    for (k, v) in labels {
        req.labels.insert((*k).into(), (*v).into());
    }
    node.spawn_role_by(caller, req, &b.stamp).map(|i| i.id)
}

/// A node with a project overseer `o` (`lead`, `project=a`) and its child
/// `oc`; the user's root shell `shell` in `a`; `same` (`a`) and its child
/// `same_kid`; `other` (`b`); `none` (no project); `prefix` (`a-b`).
struct Proj {
    _dir: tempfile::TempDir,
    node: Node,
    o: u64,
    oc: u64,
    shell: u64,
    same: u64,
    same_kid: u64,
    other: u64,
    none: u64,
    prefix: u64,
}

impl Proj {
    fn new() -> Proj {
        let dir = tempfile::tempdir().unwrap();
        let roles = dir.path().join("roles");
        std::fs::create_dir_all(&roles).unwrap();
        std::fs::write(roles.join("lead.toml"), LEAD).unwrap();
        let node = Node::open(dir.path()).unwrap();
        let o = spawn_lead(&node, Caller::User, &[("project", "a")]).unwrap();
        let oc = node.spawn_by(Caller::Agent(o), sleeper(&[])).unwrap().id;
        let shell = node
            .spawn(sleeper(&[("kind", "shell"), ("project", "a")]))
            .unwrap()
            .id;
        let same = node.spawn(sleeper(&[("project", "a")])).unwrap().id;
        let same_kid = node.spawn_by(Caller::Agent(same), sleeper(&[])).unwrap().id;
        let other = node.spawn(sleeper(&[("project", "b")])).unwrap().id;
        let none = node.spawn(sleeper(&[])).unwrap().id;
        let prefix = node.spawn(sleeper(&[("project", "a-b")])).unwrap().id;
        Proj {
            _dir: dir,
            node,
            o,
            oc,
            shell,
            same,
            same_kid,
            other,
            none,
            prefix,
        }
    }

    fn seen(&self, a: u64) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .node
            .list_for(Caller::Agent(a), &Labels::new())
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

impl Drop for Proj {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

#[test]
fn project_overseer_reaches_same_project_only() {
    let f = Proj::new();
    assert_eq!(f.node.reach(f.o).unwrap(), Reach::Project("a".into()));
    // Its own child inherited `project=a`.
    assert_eq!(f.seen(f.o), [f.oc, f.same, f.same_kid]);
    let o = Caller::Agent(f.o);
    let sent = f
        .node
        .send_message(o, &to(&[f.same, f.same_kid], "hi"))
        .unwrap();
    assert_eq!(sent.agent_ids, [f.same, f.same_kid]);
    for id in [f.other, f.none, f.prefix] {
        let e = f.node.send_message(o, &to(&[id], "no")).unwrap_err();
        assert!(is_forbidden(&e), "{id}: {e}");
        assert!(e.to_string().contains("reach"), "{e}");
    }
    // A bare wait covers the project, nothing else.
    let news = |agent| Notice::State {
        agent,
        state: WaitState::Done,
    };
    for (agent, hit) in [(f.same, true), (f.other, false), (f.none, false)] {
        let m = f
            .node
            .wait_check(o, &spec(None), Some(&news(agent)))
            .unwrap();
        assert_eq!(m.len(), usize::from(hit), "{agent}: {m:?}");
    }
    // Forgetting exited agents keeps to the project.
    for id in [f.same_kid, f.other] {
        f.node.kill(id).unwrap();
        wait_exit(&f.node, id);
    }
    let out = f.node.forget_by(o, &[], true, &Labels::new(), None);
    let out: Vec<u64> = out.unwrap().forgotten;
    assert_eq!(out, [f.same_kid]);
    // Broadcasts stay in its subtree (as for "fleet").
    let req = SendMessage {
        body: "all".into(),
        broadcast: Broadcast::Descendants as i32,
        ..Default::default()
    };
    assert_eq!(f.node.send_message(o, &req).unwrap().agent_ids, [f.oc]);
}

#[test]
fn project_overseer_never_reaches_root_shells_or_itself() {
    let f = Proj::new();
    let o = Caller::Agent(f.o);
    assert!(!f.seen(f.o).contains(&f.shell));
    assert!(!f.seen(f.o).contains(&f.o));
    for id in [f.shell, f.o] {
        let e = f.node.send_message(o, &to(&[id], "no")).unwrap_err();
        assert!(is_forbidden(&e), "{id}: {e}");
    }
}

#[test]
fn relabel_moves_agent_out_of_reach() {
    let f = Proj::new();
    let set = |id: u64, v: &str| {
        f.node
            .set_labels(id, [("project".to_string(), v.to_string())].into(), &[])
            .unwrap();
    };
    set(f.same, "b");
    set(f.other, "a");
    assert_eq!(f.seen(f.o), [f.oc, f.same_kid, f.other]);
    // The user moves the overseer itself.
    set(f.o, "b");
    assert_eq!(f.node.reach(f.o).unwrap(), Reach::Project("b".into()));
    // Its own child (still `a`) stays in reach: `D(a)` always is.
    assert_eq!(f.seen(f.o), [f.oc, f.same]);
    // And takes its project away: descendants only.
    f.node
        .set_labels(f.o, Labels::new(), &["project".into()])
        .unwrap();
    assert_eq!(f.node.reach(f.o).unwrap(), Reach::Descendants);
    assert_eq!(f.seen(f.o), [f.oc]);
}

#[test]
fn no_project_label_means_descendants() {
    let f = Proj::new();
    let bare = spawn_lead(&f.node, Caller::User, &[]).unwrap();
    assert_eq!(f.node.reach(bare).unwrap(), Reach::Descendants);
    assert_eq!(f.seen(bare), Vec::<u64>::new());
    let empty = spawn_lead(&f.node, Caller::User, &[("project", "")]).unwrap();
    assert_eq!(f.node.reach(empty).unwrap(), Reach::Descendants);
}

#[test]
fn child_of_agent_never_gets_project_reach() {
    let f = Proj::new();
    // `lead` may start `lead` (spawnable_by), but a child is never a root.
    let kid = spawn_lead(&f.node, Caller::Agent(f.o), &[]).unwrap();
    assert_eq!(f.node.reach(kid).unwrap(), Reach::Descendants);
    assert_eq!(f.seen(kid), Vec::<u64>::new());
}

#[test]
fn project_spawn_stays_descendant_scoped() {
    let f = Proj::new();
    let kid = f
        .node
        .spawn_by(Caller::Agent(f.o), sleeper(&[("x", "1")]))
        .unwrap();
    assert_eq!(kid.labels.get("fleet.parent"), Some(&f.o.to_string()));
    assert_eq!(kid.labels.get("project").map(String::as_str), Some("a"));
    // It cannot start an agent in another project.
    let e = f
        .node
        .spawn_by(Caller::Agent(f.o), sleeper(&[("project", "b")]))
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
}

/// Spawns user role `name` from `body` as the user, with `labels` added.
fn spawn_role(node: &Node, name: &str, body: &str, labels: &[(&str, &str)]) -> u64 {
    std::fs::write(node.state_dir().join(format!("roles/{name}.toml")), body).unwrap();
    let ctx = Context {
        state_dir: node.state_dir(),
        lookup_dir: None,
        program_dirs: &[],
        modules: Ok(&[]),
    };
    let role = roles::resolve(&RealFs, &ctx, name).expect("the role resolves");
    let ask = Ask {
        from_dir: std::env::temp_dir().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let b = roles::build(&role, &ask, Path::new("/home"), &[], 1).unwrap();
    let mut req = SpawnAgent {
        program: b.program,
        args: b.args,
        env: b.env.into_iter().collect(),
        labels: b.labels.into_iter().collect::<Labels>(),
        ..Default::default()
    };
    for (k, v) in labels {
        req.labels.insert((*k).into(), (*v).into());
    }
    node.spawn_role_by(Caller::User, req, &b.stamp).unwrap().id
}

#[test]
fn project_overseer_never_reaches_overseers_in_its_project() {
    let f = Proj::new();
    let fleet = spawn_role(
        &f.node,
        "overseer",
        "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n\
         spawnable_by = [\"user\"]\nmanages = \"fleet\"\n",
        &[("project", "a")],
    );
    assert_eq!(f.node.reach(fleet).unwrap(), Reach::Fleet);
    // A peer: another project overseer of the same project.
    let peer = spawn_lead(&f.node, Caller::User, &[("project", "a")]).unwrap();
    // A project-role root with no project yet is an overseer too.
    let bare = spawn_lead(&f.node, Caller::User, &[]).unwrap();
    f.node
        .set_labels(bare, [("project".to_string(), "a".to_string())].into(), &[])
        .unwrap();
    let seen = f.seen(f.o);
    for id in [fleet, peer, bare] {
        assert!(!seen.contains(&id), "{id} in {seen:?}");
        let e = f
            .node
            .send_message(Caller::Agent(f.o), &to(&[id], "do it"))
            .unwrap_err();
        assert!(is_forbidden(&e), "{id}: {e}");
    }
    assert_eq!(seen, [f.oc, f.same, f.same_kid]);
    // The fleet overseer still reaches them all.
    assert!(f.seen(fleet).contains(&f.o) && f.seen(fleet).contains(&peer));
}

#[test]
fn project_reach_keeps_its_descendants_whatever_their_label() {
    let f = Proj::new();
    f.node
        .set_labels(f.oc, [("project".to_string(), "b".to_string())].into(), &[])
        .unwrap();
    assert_eq!(f.seen(f.o), [f.oc, f.same, f.same_kid]);
    f.node
        .send_message(Caller::Agent(f.o), &to(&[f.oc], "hi"))
        .unwrap();
}

#[test]
fn a_named_wait_drops_a_target_relabelled_out_of_reach() {
    let f = Proj::new();
    let o = Caller::Agent(f.o);
    let news = Notice::State {
        agent: f.same,
        state: WaitState::Done,
    };
    let named = spec(Some(vec![f.same]));
    assert_eq!(f.node.wait_check(o, &named, Some(&news)).unwrap().len(), 1);
    f.node
        .set_labels(
            f.same,
            [("project".to_string(), "b".to_string())].into(),
            &[],
        )
        .unwrap();
    assert!(
        f.node
            .wait_check(o, &named, Some(&news))
            .unwrap()
            .is_empty()
    );
    // A descendant named stays a target.
    let kid = Notice::State {
        agent: f.oc,
        state: WaitState::Done,
    };
    let m = f
        .node
        .wait_check(o, &spec(Some(vec![f.oc])), Some(&kid))
        .unwrap();
    assert_eq!(m.len(), 1);
}
