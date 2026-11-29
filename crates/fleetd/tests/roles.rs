//! Roles over the wire (ADR 0131, 0132): `ListRoles`, `ShowRole` and
//! `SaveRole` against a real daemon with a temp state dir and a temp repo;
//! what agents may and may not do with them.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fleet_client::Connection;
use fleet_proto::{
    ListRoles, RoleManages, RoleSource, RoleSpec, SaveRole, ShowRole, SpawnAgent, request,
    response, show_role,
};

struct Daemon(Child);

impl Daemon {
    fn start(dir: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_fleetd"))
            .env("FLEETD_LOGIN_ENV", "off")
            .arg("--state-dir")
            .arg(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fleetd");
        let sock = dir.join("fleetd.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(Instant::now() < deadline, "daemon not ready within 5s");
            std::thread::sleep(Duration::from_millis(5));
        }
        Daemon(child)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn list(c: &mut Connection, from_dir: &Path) -> fleet_proto::RoleList {
    let req = ListRoles {
        from_dir: from_dir.to_string_lossy().into_owned(),
    };
    match c.call(request::Kind::ListRoles(req)).unwrap() {
        response::Kind::RoleList(l) => *l,
        other => panic!("{other:?}"),
    }
}

fn show(c: &mut Connection, target: show_role::Target) -> fleet_client::Result<response::Kind> {
    c.call(request::Kind::ShowRole(Box::new(ShowRole {
        target: Some(target),
        from_dir: String::new(),
    })))
}

fn save(c: &mut Connection, name: &str, replace: bool) -> fleet_client::Result<response::Kind> {
    c.call(request::Kind::SaveRole(Box::new(SaveRole {
        spec: Some(RoleSpec {
            name: name.into(),
            program: vec!["claude".into()],
            spawnable_by: vec!["user".into()],
            manages: RoleManages::Fleet as i32,
            ..Default::default()
        }),
        instructions: "Oversee.".into(),
        replace,
    })))
}

/// A user-spawned agent's token.
fn agent_token(user: &mut Connection, dir: &Path, file: &str) -> (u64, String) {
    let tok = dir.join(file);
    let script = format!(
        "printf %s \"$FLEET_AGENT_TOKEN\" > {0}.tmp && mv {0}.tmp {0}; exec sleep 600",
        tok.display()
    );
    let req = SpawnAgent {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script],
        ..Default::default()
    };
    let id = match user.call(request::Kind::Spawn(Box::new(req))).unwrap() {
        response::Kind::Spawned(info) => info.id,
        other => panic!("{other:?}"),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(s) = std::fs::read_to_string(&tok) {
            return (id, s);
        }
        assert!(Instant::now() < deadline, "token never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_user_lists_shows_and_saves_roles() {
    let dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    std::fs::create_dir_all(repo.path().join(".fleet/roles")).unwrap();
    std::fs::write(
        repo.path().join(".fleet/roles/coder.toml"),
        "program = [\"claude\"]\nvars = [\"issue\"]\nspawnable_by = [\"user\", \"overseer\"]\n",
    )
    .unwrap();
    std::fs::write(
        repo.path().join(".fleet/roles/overseer.toml"),
        "program = [\"claude\"]\n",
    )
    .unwrap();
    // No built-ins, so the listing does not depend on this machine's PATH.
    std::fs::write(dir.path().join("config.toml"), "[gui]\npresets = []\n").unwrap();
    let _d = Daemon::start(dir.path());
    let mut user = Connection::unix(&dir.path().join("fleetd.sock"), "user").unwrap();

    assert!(matches!(
        save(&mut user, "overseer", false).unwrap(),
        response::Kind::Ack(_)
    ));
    let e = save(&mut user, "overseer", false).unwrap_err();
    assert_eq!(e.to_string(), "role \"overseer\" exists");
    assert!(matches!(
        save(&mut user, "overseer", true).unwrap(),
        response::Kind::Ack(_)
    ));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("roles/overseer.md")).unwrap(),
        "Oversee."
    );

    let l = list(&mut user, repo.path());
    assert!(l.presets_in_use);
    let rows: Vec<(String, i32, i32)> = l
        .roles
        .iter()
        .map(|r| (r.spec.clone().unwrap().name, r.source, r.shadowed_by))
        .collect();
    assert_eq!(
        rows,
        [
            ("overseer".into(), RoleSource::RoleUser as i32, 0),
            ("coder".into(), RoleSource::RoleProject as i32, 0),
            (
                "overseer".into(),
                RoleSource::RoleProject as i32,
                RoleSource::RoleUser as i32
            ),
        ]
    );
    // Without a folder: no project roles.
    assert_eq!(list(&mut user, Path::new("")).roles.len(), 1);

    let detail = match show(&mut user, show_role::Target::Name("overseer".into())).unwrap() {
        response::Kind::RoleDetail(d) => d,
        other => panic!("{other:?}"),
    };
    assert_eq!(detail.instructions, "Oversee.");
    let role = detail.role.unwrap();
    assert_eq!(role.spec.unwrap().manages, RoleManages::Fleet as i32);
    let e = show(&mut user, show_role::Target::Name("nope".into())).unwrap_err();
    assert_eq!(
        e.to_string(),
        "unknown role \"nope\" (fleet role list shows the roles)"
    );
}

#[test]
fn agents_read_roles_but_never_write_them() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "[gui]\npresets = []\n").unwrap();
    let _d = Daemon::start(dir.path());
    let sock = dir.path().join("fleetd.sock");
    let mut user = Connection::unix(&sock, "user").unwrap();
    assert!(matches!(
        save(&mut user, "overseer", false).unwrap(),
        response::Kind::Ack(_)
    ));
    let (_a, token) = agent_token(&mut user, dir.path(), "a.tok");
    let (b, _) = agent_token(&mut user, dir.path(), "b.tok");
    let mut agent = Connection::unix_as(&sock, "agent", Some(&token)).unwrap();

    assert_eq!(list(&mut agent, Path::new("/")).roles.len(), 1);
    assert!(matches!(
        show(&mut agent, show_role::Target::Name("overseer".into())).unwrap(),
        response::Kind::RoleDetail(_)
    ));
    let e = save(&mut agent, "mine", false).unwrap_err();
    assert!(e.is_forbidden(), "{e}");
    assert_eq!(e.to_string(), "forbidden: agents cannot write roles");
    assert!(!dir.path().join("roles/mine.toml").exists());
    // Another agent's snapshot is out of reach (a sibling, not a child).
    let e = show(&mut agent, show_role::Target::AgentId(b)).unwrap_err();
    assert!(e.is_forbidden(), "{e}");
}
