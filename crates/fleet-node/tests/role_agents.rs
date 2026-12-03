//! Role agents in the node (ADR 0133, the M4b spec §3, §5): `fleet.role`
//! and the snapshot stored with the agent, the reach from `manages`,
//! `spawnable_by` against the caller's own role, and a role agent's
//! restart from its current definition or its snapshot.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use fleet_node::node::{Node, ROLE_LABEL};
use fleet_node::roles::{self, Ask, Context, RealFs, RoleStamp, Source};
use fleet_node::scope::{Caller, FORBIDDEN_PREFIX, Reach};
use fleet_node::store::Labels;
use fleet_proto::SpawnAgent;

const SLEEP: &str = r#"program = ["/bin/sh", "-c", "exec sleep 600"]"#;

fn write_role(state: &Path, name: &str, body: &str) {
    let dir = state.join("roles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.toml")), body).unwrap();
}

/// The spawn and stamp of user role `name`, as the daemon builds them.
fn built(node: &Node, name: &str, ask: &Ask) -> (SpawnAgent, RoleStamp) {
    let ctx = Context {
        state_dir: node.state_dir(),
        lookup_dir: None,
        program_dirs: &[],
        modules: Ok(&[]),
    };
    let role = roles::resolve(&RealFs, &ctx, name).expect("the role resolves");
    let b = roles::build(&role, ask, Path::new("/home"), &[], 1).unwrap();
    let req = SpawnAgent {
        program: b.program,
        args: b.args,
        cwd: b.cwd,
        env: b.env.into_iter().collect(),
        labels: b.labels.into_iter().collect::<Labels>(),
        ..Default::default()
    };
    (req, b.stamp)
}

fn ask() -> Ask {
    Ask {
        from_dir: std::env::temp_dir().to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn is_forbidden(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied && e.to_string().starts_with(FORBIDDEN_PREFIX)
}

fn kill_and_wait(node: &Node, id: u64) {
    node.kill(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while node.exit_code(id).is_none() {
        assert!(Instant::now() < deadline, "agent {id} did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_role_spawn_sets_fleet_role_and_stores_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let node = Node::open(dir.path()).unwrap();
    let (req, stamp) = built(&node, "overseer", &ask());
    let info = node.spawn_role_by(Caller::User, req, &stamp).unwrap();
    assert_eq!(
        info.labels.get(ROLE_LABEL).map(String::as_str),
        Some("overseer")
    );
    assert_eq!(
        node.role_of(info.id).unwrap(),
        Some(("overseer".into(), Source::User))
    );
    assert_eq!(node.role_snapshot(info.id).unwrap(), Some(stamp.snapshot));
    assert_eq!(node.reach(info.id).unwrap(), Reach::Fleet);
    // A plain agent: no role, the M3 reach; its child of a role agent has
    // no role either (narrowing drops `fleet.*`).
    let plain = node
        .spawn_by(
            Caller::Agent(info.id),
            SpawnAgent {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exec sleep 600".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!plain.labels.contains_key(ROLE_LABEL));
    assert_eq!(node.role_of(plain.id).unwrap(), None);
    assert_eq!(node.reach(plain.id).unwrap(), Reach::Descendants);
    node.shutdown();
}

#[test]
fn a_failed_role_spawn_leaves_no_agent_and_no_row() {
    let dir = tempfile::tempdir().unwrap();
    write_role(dir.path(), "gone", r#"program = ["/no/such/program"]"#);
    let node = Node::open(dir.path()).unwrap();
    let (req, stamp) = built(&node, "gone", &ask());
    assert!(node.spawn_role_by(Caller::User, req, &stamp).is_err());
    assert!(node.list().unwrap().is_empty());
    node.shutdown();
}

#[test]
fn fleet_role_cannot_be_set_by_the_user_or_an_agent() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    let with_role = || SpawnAgent {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "exec sleep 600".into()],
        labels: [(ROLE_LABEL.to_owned(), "overseer".to_owned())].into(),
        ..Default::default()
    };
    assert!(node.spawn(with_role()).is_err());
    let a = node
        .spawn(SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            ..Default::default()
        })
        .unwrap()
        .id;
    assert!(node.spawn_by(Caller::Agent(a), with_role()).is_err());
    let set: Labels = [(ROLE_LABEL.to_owned(), "x".to_owned())].into();
    let e = node.set_labels(a, set, &[]).unwrap_err();
    assert!(e.to_string().contains("reserved"), "{e}");
    let e = node.set_labels(a, Labels::new(), &[ROLE_LABEL.to_owned()]);
    assert!(e.is_err());
    node.shutdown();
}

#[test]
fn a_role_label_that_conflicts_with_an_inherited_one_is_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    write_role(
        dir.path(),
        "coder",
        &format!("{SLEEP}\nlabels = {{ project = \"other\" }}\n"),
    );
    let node = Node::open(dir.path()).unwrap();
    let parent = node
        .spawn(SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            labels: [("project".to_owned(), "fleetd".to_owned())].into(),
            ..Default::default()
        })
        .unwrap()
        .id;
    let (req, stamp) = built(&node, "coder", &ask());
    let e = node
        .spawn_role_by(Caller::Agent(parent), req, &stamp)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    assert!(e.to_string().contains("\"project\""), "{e}");
    node.shutdown();
}

#[test]
fn spawnable_by_is_matched_against_the_callers_own_role_and_source() {
    let dir = tempfile::tempdir().unwrap();
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let node = Node::open(dir.path()).unwrap();
    let (req, stamp) = built(&node, "overseer", &ask());
    let o = node.spawn_role_by(Caller::User, req, &stamp).unwrap().id;
    let only_overseer = roles::SpawnableBy::Only(vec!["overseer".into()]);
    let user_side = roles::SpawnableBy::Only(vec!["user".into()]);
    // The overseer (a user role) may spawn what names it.
    node.may_spawn_role(Caller::Agent(o), "coder", Source::Project, &only_overseer)
        .unwrap();
    node.may_spawn_role(Caller::Agent(o), "coder", Source::User, &only_overseer)
        .unwrap();
    // Not a user-only role; and the user not a role that does not name
    // the user.
    let e = node
        .may_spawn_role(Caller::Agent(o), "overseer", Source::User, &user_side)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    assert_eq!(
        e.to_string(),
        "forbidden: role overseer is spawnable only by the user"
    );
    assert!(
        node.may_spawn_role(Caller::User, "coder", Source::User, &only_overseer)
            .is_err()
    );
    node.may_spawn_role(Caller::User, "overseer", Source::User, &user_side)
        .unwrap();
    // A plain agent counts only under "any".
    let plain = node
        .spawn(SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            ..Default::default()
        })
        .unwrap()
        .id;
    assert!(
        node.may_spawn_role(
            Caller::Agent(plain),
            "coder",
            Source::Project,
            &only_overseer
        )
        .is_err()
    );
    node.may_spawn_role(
        Caller::Agent(plain),
        "x",
        Source::Project,
        &roles::SpawnableBy::Any,
    )
    .unwrap();
    node.shutdown();
}

/// Spawns user role `coder` (var `issue`) as the user and stops it.
fn exited_coder(node: &Node, state: &Path, body: &str) -> u64 {
    write_role(state, "coder", body);
    let mut a = ask();
    a.vars = BTreeMap::from([("issue".to_owned(), "7".to_owned())]);
    a.prompt = "go".into();
    let (req, stamp) = built(node, "coder", &a);
    let id = node.spawn_role_by(Caller::User, req, &stamp).unwrap().id;
    kill_and_wait(node, id);
    id
}

const CODER: &str = r#"program = ["/bin/sh", "-c", "exec sleep 600"]
instructions_text = "fix {issue}"
vars = ["issue"]
env = { STAGE = "one" }
"#;

#[test]
fn a_restart_uses_the_current_definition_with_the_snapshots_vars() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    let old = exited_coder(&node, dir.path(), CODER);
    write_role(
        dir.path(),
        "coder",
        &(CODER.replace("fix {issue}", "fix {issue} well") + "labels = { team = \"t\" }\n"),
    );
    let out = node.restart(old, 80, 24, None).unwrap();
    assert_eq!(out.note, None);
    let info = out.info;
    assert_eq!(
        info.args,
        ["-c", "exec sleep 600", "fix 7 well\n\ngo"].map(String::from)
    );
    assert_eq!(info.labels.get("team").map(String::as_str), Some("t"));
    assert_eq!(
        info.labels.get(ROLE_LABEL).map(String::as_str),
        Some("coder")
    );
    let snap = node.role_snapshot(info.id).unwrap().unwrap();
    assert_eq!(snap.instructions, "fix 7 well");
    assert_eq!(snap.vars.get("issue").map(String::as_str), Some("7"));
    assert_eq!(node.role_snapshot(old).unwrap(), None);
    node.shutdown();
}

#[test]
fn a_restart_falls_back_to_the_snapshot_with_a_note() {
    for (case, edit, note) in [
        (
            "deleted",
            None,
            "role \"coder\" not found; restarted from its snapshot",
        ),
        ("broken", Some("program = 3\n".to_owned()), "fails to load"),
        (
            "new var",
            Some(CODER.replace("vars = [\"issue\"]", "vars = [\"issue\", \"pr\"]")),
            "changed its vars (role coder needs --var pr=…); restarted from its snapshot",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let node = Node::open(dir.path()).unwrap();
        let old = exited_coder(&node, dir.path(), CODER);
        let file = dir.path().join("roles/coder.toml");
        match edit {
            None => std::fs::remove_file(&file).unwrap(),
            Some(body) => std::fs::write(&file, body).unwrap(),
        }
        let out = node.restart(old, 80, 24, None).unwrap();
        let got = out.note.expect(case);
        assert!(got.contains(note), "{case}: {got}");
        // As it was spawned.
        assert_eq!(
            out.info.args,
            ["-c", "exec sleep 600", "fix 7\n\ngo"].map(String::from),
            "{case}"
        );
        assert_eq!(
            out.info.labels.get(ROLE_LABEL).map(String::as_str),
            Some("coder")
        );
        assert_eq!(
            node.role_snapshot(out.info.id)
                .unwrap()
                .unwrap()
                .instructions,
            "fix 7"
        );
        node.shutdown();
    }
}

#[test]
fn a_restart_checks_spawnable_by_against_the_restarter() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    let body = format!("{CODER}spawnable_by = [\"user\"]\n");
    let old = exited_coder(&node, dir.path(), &body);
    // A fleet agent reaches it but may not start a user-only role.
    let o = node
        .spawn(SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            ..Default::default()
        })
        .unwrap()
        .id;
    node.set_reach_for_test(o, Reach::Fleet);
    let e = node
        .restart_by(Caller::Agent(o), old, 80, 24, None)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    // The same with the role deleted: the snapshot's `spawnable_by`.
    std::fs::remove_file(dir.path().join("roles/coder.toml")).unwrap();
    let e = node
        .restart_by(Caller::Agent(o), old, 80, 24, None)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    // The user may.
    let out = node.restart(old, 80, 24, None).unwrap();
    assert!(out.note.is_some());
    node.shutdown();
}

// ---- review fixes (ADR 0133) ----

/// [`built`], with project roles looked up from `lookup`.
fn built_from(node: &Node, name: &str, ask: &Ask, lookup: &Path) -> (SpawnAgent, RoleStamp) {
    let ctx = Context {
        state_dir: node.state_dir(),
        lookup_dir: Some(lookup),
        program_dirs: &[],
        modules: Ok(&[]),
    };
    let role = roles::resolve(&RealFs, &ctx, name).expect("the role resolves");
    let b = roles::build(&role, ask, Path::new("/home"), &[], 1).unwrap();
    let req = SpawnAgent {
        program: b.program,
        args: b.args,
        cwd: b.cwd,
        env: b.env.into_iter().collect(),
        labels: b.labels.into_iter().collect::<Labels>(),
        ..Default::default()
    };
    (req, b.stamp)
}

fn sleeper() -> SpawnAgent {
    SpawnAgent {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "exec sleep 600".into()],
        ..Default::default()
    }
}

/// A checkout with project role `name`.
fn repo_with(name: &str, body: &str) -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    std::fs::create_dir_all(repo.path().join(".fleet/roles")).unwrap();
    std::fs::write(repo.path().join(format!(".fleet/roles/{name}.toml")), body).unwrap();
    repo
}

#[test]
fn a_restart_never_takes_a_user_role_that_appeared_under_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    let repo = repo_with("overseer", SLEEP);
    let a = node.spawn(sleeper()).unwrap().id;
    let mut ask = ask();
    ask.from_dir = repo.path().to_string_lossy().into_owned();
    let (req, stamp) = built_from(&node, "overseer", &ask, repo.path());
    assert_eq!(stamp.source, Source::Project);
    let c = node
        .spawn_role_by(Caller::Agent(a), req, &stamp)
        .unwrap()
        .id;
    kill_and_wait(&node, c);
    // The user writes their own overseer, which manages the fleet.
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let out = node.restart(c, 80, 24, None).unwrap();
    let note = out.note.unwrap();
    assert!(note.contains("now comes from the user's side"), "{note}");
    let new = out.info.id;
    assert_eq!(node.reach(new).unwrap(), Reach::Descendants);
    assert_eq!(
        node.role_of(new).unwrap(),
        Some(("overseer".into(), Source::Project))
    );
    assert_eq!(
        out.info.labels.get("fleet.parent").map(String::as_str),
        Some(a.to_string().as_str())
    );
    node.shutdown();
}

#[test]
fn a_restart_never_takes_a_project_role_in_place_of_a_deleted_user_role() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    let repo = repo_with("coder", &SLEEP.replace("600", "601"));
    write_role(dir.path(), "coder", SLEEP);
    let mut ask = ask();
    ask.from_dir = repo.path().to_string_lossy().into_owned();
    let (req, stamp) = built_from(&node, "coder", &ask, repo.path());
    assert_eq!(stamp.source, Source::User);
    let c = node.spawn_role_by(Caller::User, req, &stamp).unwrap().id;
    kill_and_wait(&node, c);
    std::fs::remove_file(dir.path().join("roles/coder.toml")).unwrap();
    let out = node.restart(c, 80, 24, None).unwrap();
    assert!(out.note.unwrap().contains("now comes from a repository"));
    assert_eq!(out.info.args, ["-c", "exec sleep 600"].map(String::from));
    assert_eq!(
        node.role_of(out.info.id).unwrap(),
        Some(("coder".into(), Source::User))
    );
    node.shutdown();
}

#[test]
fn a_snapshot_fallback_drops_fleet_the_role_no_longer_grants() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::open(dir.path()).unwrap();
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let (req, stamp) = built(&node, "overseer", &ask());
    let o = node.spawn_role_by(Caller::User, req, &stamp).unwrap().id;
    assert_eq!(node.reach(o).unwrap(), Reach::Fleet);
    kill_and_wait(&node, o);
    // Edited to descendants, and a var added: the snapshot is used, but
    // without the fleet.
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nvars = [\"x\"]\n"),
    );
    let out = node.restart(o, 80, 24, None).unwrap();
    let note = out.note.unwrap();
    assert!(note.contains("without manages = \"fleet\""), "{note}");
    assert_eq!(node.reach(out.info.id).unwrap(), Reach::Descendants);
    node.shutdown();
}

#[test]
fn an_agent_never_starts_a_role_that_manages_the_fleet() {
    let dir = tempfile::tempdir().unwrap();
    write_role(
        dir.path(),
        "overseer",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let node = Node::open(dir.path()).unwrap();
    let a = node.spawn(sleeper()).unwrap().id;
    let (req, stamp) = built(&node, "overseer", &ask());
    let e = node
        .spawn_role_by(Caller::Agent(a), req, &stamp)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    node.shutdown();
}

#[test]
fn a_role_agent_can_be_renamed_and_labelled() {
    let dir = tempfile::tempdir().unwrap();
    write_role(dir.path(), "coder", SLEEP);
    let node = Node::open(dir.path()).unwrap();
    let (req, stamp) = built(&node, "coder", &ask());
    let root = node.spawn_role_by(Caller::User, req, &stamp).unwrap().id;
    let (req, stamp) = built(&node, "coder", &ask());
    let child = node
        .spawn_role_by(Caller::Agent(root), req, &stamp)
        .unwrap()
        .id;
    for id in [root, child] {
        let set: Labels = [
            ("name".to_owned(), format!("renamed-{id}")),
            ("team".to_owned(), "a".to_owned()),
        ]
        .into();
        node.set_labels(id, set, &[]).unwrap();
        node.set_labels(id, Labels::new(), &["team".to_owned()])
            .unwrap();
        let info = node
            .list()
            .unwrap()
            .into_iter()
            .find(|a| a.id == id)
            .unwrap();
        assert_eq!(info.labels.get("name"), Some(&format!("renamed-{id}")));
        assert!(!info.labels.contains_key("team"));
        assert_eq!(
            info.labels.get(ROLE_LABEL).map(String::as_str),
            Some("coder")
        );
    }
    node.shutdown();
}

const LEAD: &str = "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n\
                    spawnable_by = [\"user\", \"lead\"]\nmanages = \"project\"\n";

/// A node with user role `lead` (`manages = "project"`), a lead `o` in
/// project `a` and a second lead `l2` in `a`, exited.
fn leads() -> (tempfile::TempDir, Node, u64, u64) {
    let dir = tempfile::tempdir().unwrap();
    write_role(dir.path(), "lead", LEAD);
    let node = Node::open(dir.path()).unwrap();
    let lead = |node: &Node| {
        let (mut req, stamp) = built(node, "lead", &ask());
        req.labels.insert("project".into(), "a".into());
        node.spawn_role_by(Caller::User, req, &stamp).unwrap().id
    };
    let o = lead(&node);
    let l2 = lead(&node);
    assert_eq!(node.reach(l2).unwrap(), Reach::Project("a".into()));
    kill_and_wait(&node, l2);
    (dir, node, o, l2)
}

#[test]
fn the_users_restart_keeps_the_project_reach() {
    let (_dir, node, _o, l2) = leads();
    let out = node.restart(l2, 80, 24, None).unwrap();
    assert_eq!(out.note, None);
    assert_eq!(node.reach(out.info.id).unwrap(), Reach::Project("a".into()));
    node.shutdown();
}

#[test]
fn an_agents_restart_of_a_root_lead_gives_descendants() {
    let (_dir, node, o, l2) = leads();
    let out = node.restart_by(Caller::Agent(o), l2, 80, 24, None).unwrap();
    assert!(!out.info.labels.contains_key("fleet.parent"));
    assert_eq!(node.reach(out.info.id).unwrap(), Reach::Descendants);
    let note = out.note.unwrap();
    assert!(note.contains("without manages = \"project\""), "{note}");
    // The user's restart of it afterwards does not widen it back.
    kill_and_wait(&node, out.info.id);
    let again = node.restart(out.info.id, 80, 24, None).unwrap();
    assert_eq!(node.reach(again.info.id).unwrap(), Reach::Descendants);
    node.shutdown();
}

#[test]
fn a_project_role_edited_down_falls_back_without_the_project() {
    let (dir, node, _o, l2) = leads();
    // Edited to descendants, and a var added: the snapshot, narrowed.
    write_role(
        dir.path(),
        "lead",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nvars = [\"x\"]\n"),
    );
    let out = node.restart(l2, 80, 24, None).unwrap();
    let note = out.note.unwrap();
    assert!(note.contains("without manages = \"project\""), "{note}");
    assert_eq!(node.reach(out.info.id).unwrap(), Reach::Descendants);
    node.shutdown();
}

#[test]
fn a_fallback_restart_checks_the_current_spawnable_by_too() {
    let (dir, node, o, l2) = leads();
    // The user makes `lead` user-only (and breaks the rebuild with a var):
    // the snapshot still lists `lead`, the role no longer does.
    write_role(
        dir.path(),
        "lead",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"project\"\nvars = [\"x\"]\n"),
    );
    let e = node
        .restart_by(Caller::Agent(o), l2, 80, 24, None)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    // And as a fleet role.
    write_role(
        dir.path(),
        "lead",
        &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
    );
    let e = node
        .restart_by(Caller::Agent(o), l2, 80, 24, None)
        .unwrap_err();
    assert!(is_forbidden(&e), "{e}");
    node.shutdown();
}
