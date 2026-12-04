//! Installed modules over the wire (ADR 0182; modules spec §2) against a
//! real daemon with a temp state dir: add from a folder and from a bare git
//! repository, pins, approvals, a changed folder, update, rm, enable,
//! disable, reload; that agents may not manage modules; and that the
//! built-ins are listed as built-in and cannot be removed (ADR 0180 §6).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fleet_client::Connection;
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionSpec, InstalledModule, ListActions, ListRoles, ModuleAdd, ModuleDisable, ModuleEnable,
    ModuleList, ModulePlan, ModuleReload, ModuleRemove, ModuleUpdate, ParamValue, ReadInbox,
    RoleDetail, RoleInfo, RoleSource, RunAction, ShowRole, SpawnAgent, SpawnRole, request,
    response, show_role, view,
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

fn manifest(name: &str, caps: &[&str]) -> String {
    let caps = caps
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "schema = 1\nname = \"{name}\"\nversion = \"0.1.0\"\napi = \"fleet:module@1\"\n\
         description = \"Pods\"\n\n[core]\ncapabilities = [{caps}]\n"
    )
}

fn package(dir: &Path, name: &str, caps: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("module.toml"), manifest(name, caps)).unwrap();
    std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    state: tempfile::TempDir,
    src: tempfile::TempDir,
    _d: Daemon,
    user: Connection,
}

fn fixture() -> Fixture {
    let state = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let d = Daemon::start(state.path());
    let user = Connection::unix(&state.path().join("fleetd.sock"), "user").unwrap();
    Fixture {
        state,
        src,
        _d: d,
        user,
    }
}

impl Fixture {
    fn modules(&self) -> PathBuf {
        self.state.path().join("modules")
    }

    fn call(&mut self, kind: request::Kind) -> Result<response::Kind, String> {
        self.user.call(kind).map_err(|e| e.to_string())
    }

    fn add(&mut self, source: &str, approve_hash: &str) -> Result<ModulePlan, String> {
        let req = ModuleAdd {
            source: source.into(),
            approve_hash: approve_hash.into(),
        };
        match self.call(request::Kind::ModuleAdd(req))? {
            response::Kind::ModulePlan(p) => Ok(*p),
            other => panic!("{other:?}"),
        }
    }

    /// Adds `source` with the user's approval of what it showed.
    fn add_approved(&mut self, source: &str) -> ModulePlan {
        let shown = self.add(source, "").unwrap();
        assert!(!shown.done);
        let done = self.add(source, &shown.hash).unwrap();
        assert!(done.done);
        done
    }

    fn update(&mut self, name: &str, approve_hash: &str) -> Result<ModulePlan, String> {
        let req = ModuleUpdate {
            name: name.into(),
            approve_hash: approve_hash.into(),
        };
        match self.call(request::Kind::ModuleUpdate(req))? {
            response::Kind::ModulePlan(p) => Ok(*p),
            other => panic!("{other:?}"),
        }
    }

    /// Every listed module, the built-ins first.
    fn ls_all(&mut self) -> Vec<InstalledModule> {
        match self.call(request::Kind::ModuleList(ModuleList {})).unwrap() {
            response::Kind::InstalledModules(l) => l.modules,
            other => panic!("{other:?}"),
        }
    }

    /// The installed modules (not the built-ins).
    fn ls(&mut self) -> Vec<InstalledModule> {
        self.ls_all().into_iter().filter(|m| !m.builtin).collect()
    }

    fn reload(&mut self, name: &str) -> Result<Vec<InstalledModule>, String> {
        let req = ModuleReload { name: name.into() };
        match self.call(request::Kind::ModuleReload(req))? {
            response::Kind::InstalledModules(l) => Ok(l.modules),
            other => panic!("{other:?}"),
        }
    }

    fn enable(&mut self, name: &str, on: bool) -> Result<(), String> {
        let name = name.to_string();
        let kind = if on {
            request::Kind::ModuleEnable(ModuleEnable { name })
        } else {
            request::Kind::ModuleDisable(ModuleDisable { name })
        };
        self.call(kind).map(|_| ())
    }
}

#[test]
fn adding_from_a_folder_shows_the_plan_then_installs_what_was_approved() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &["exec:kubectl", "notify"]);
    let s = src.to_str().unwrap().to_string();
    let shown = f.add(&s, "").unwrap();
    assert!(!shown.done);
    assert_eq!(shown.name, "k8s");
    assert_eq!(shown.capabilities, ["exec:kubectl", "notify"]);
    assert_eq!(shown.added, shown.capabilities, "every capability is new");
    assert_eq!(shown.commit, "");
    assert!(shown.hash.starts_with("sha256:"));
    assert!(f.ls().is_empty(), "nothing installed before approval");
    assert!(!f.modules().join("k8s").exists());
    // A stale or wrong hash only shows the plan again.
    let again = f.add(&s, "sha256:nope").unwrap();
    assert!(!again.done);
    assert!(f.ls().is_empty());
    let done = f.add(&s, &shown.hash).unwrap();
    assert!(done.done);
    assert_eq!(
        std::fs::read_to_string(f.modules().join("k8s/notes.txt")).unwrap(),
        "hello\n"
    );
    let ls = f.ls();
    assert_eq!(ls.len(), 1);
    let m = &ls[0];
    assert_eq!((m.name.as_str(), m.version.as_str()), ("k8s", "0.1.0"));
    assert_eq!(m.description, "Pods");
    assert_eq!(m.source, s);
    assert_eq!(m.hash, shown.hash);
    assert_eq!(m.capabilities, ["exec:kubectl", "notify"]);
    assert!(m.enabled);
    assert_eq!(m.problem, "");
    // Adding it again is refused.
    let e = f.add(&s, "").unwrap_err();
    assert!(e.contains("already installed"), "{e}");
}

#[test]
fn adding_from_a_bare_repository_pins_its_commit_and_hash() {
    let mut f = fixture();
    let work = f.src.path().join("work");
    package(&work, "gh-prs", &["exec:gh"]);
    git(&work, &["init", "-q"]);
    git(&work, &["add", "."]);
    git(&work, &["commit", "-qm", "one"]);
    let commit = git(&work, &["rev-parse", "HEAD"]);
    git(
        f.src.path(),
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            "gh-prs.git",
        ],
    );
    let bare = f.src.path().join("gh-prs.git");
    let done = f.add_approved(bare.to_str().unwrap());
    assert_eq!(done.commit, commit);
    let m = &f.ls()[0];
    assert_eq!(m.commit, commit);
    assert_eq!(m.hash, done.hash);
    assert!(!f.modules().join("gh-prs/.git").exists());
    // A new commit is installed by update, which pins it.
    std::fs::write(work.join("notes.txt"), "two\n").unwrap();
    git(&work, &["commit", "-qam", "two"]);
    let two = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:main"]);
    let up = f.update("gh-prs", "").unwrap();
    assert!(up.done, "no new capability: applied at once");
    assert_eq!(f.ls()[0].commit, two);
}

#[test]
fn a_changed_file_refuses_the_load_naming_the_module() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &[]);
    f.add_approved(src.to_str().unwrap());
    std::fs::write(f.modules().join("k8s/notes.txt"), "edited in place\n").unwrap();
    let problem = f.ls()[0].problem.clone();
    assert!(problem.starts_with("module k8s: "), "{problem}");
    assert!(problem.contains("fleet module update k8s"), "{problem}");
    let r = f.reload("").unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].problem, problem);
    // Disabled, it cannot be enabled again while it does not match.
    f.enable("k8s", false).unwrap();
    assert!(
        f.reload("").unwrap().is_empty(),
        "reload checks enabled ones"
    );
    let e = f.enable("k8s", true).unwrap_err();
    assert!(e.contains("module k8s"), "{e}");
    assert!(!f.ls()[0].enabled);
    // `update` reinstalls it from its source.
    let up = f.update("k8s", "").unwrap();
    assert!(up.done);
    assert_eq!(f.ls()[0].problem, "");
    assert!(!f.ls()[0].enabled, "update keeps it disabled");
    f.enable("k8s", true).unwrap();
    assert!(f.ls()[0].enabled);
}

#[test]
fn an_update_adding_a_capability_needs_approval_and_removing_one_does_not() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &["exec:kubectl", "notify"]);
    let first = f.add_approved(src.to_str().unwrap());
    // Remove one: applied at once.
    package(&src, "k8s", &["exec:kubectl"]);
    let up = f.update("k8s", "").unwrap();
    assert!(up.done);
    assert_eq!(up.removed, ["notify"]);
    assert!(up.added.is_empty());
    assert_eq!(f.ls()[0].capabilities, ["exec:kubectl"]);
    assert_ne!(f.ls()[0].hash, first.hash);
    // Add one: shown, nothing changes until it is approved.
    package(&src, "k8s", &["exec:kubectl", "spawn"]);
    let before = f.ls()[0].clone();
    let shown = f.update("k8s", "").unwrap();
    assert!(!shown.done);
    assert_eq!(shown.added, ["spawn"]);
    assert_eq!(f.ls()[0], before, "nothing changed");
    assert_eq!(
        f.ls()[0].problem,
        "",
        "the installed folder was not touched"
    );
    let done = f.update("k8s", &shown.hash).unwrap();
    assert!(done.done);
    assert_eq!(f.ls()[0].capabilities, ["exec:kubectl", "spawn"]);
    assert_eq!(f.ls()[0].hash, shown.hash);
}

#[test]
fn rm_deletes_the_folder_and_the_record() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &[]);
    f.add_approved(src.to_str().unwrap());
    assert!(f.modules().join("k8s").exists());
    let rm = |purge| {
        request::Kind::ModuleRemove(ModuleRemove {
            name: "k8s".into(),
            purge,
        })
    };
    assert!(matches!(f.call(rm(false)), Ok(response::Kind::Ack(_))));
    assert!(!f.modules().join("k8s").exists());
    assert!(f.ls().is_empty());
    let e = f.call(rm(false)).unwrap_err();
    assert!(e.contains("unknown module"), "{e}");
    // A name that is not a module name is unknown, never a path.
    let e = f
        .call(request::Kind::ModuleRemove(ModuleRemove {
            name: "../k8s".into(),
            purge: false,
        }))
        .unwrap_err();
    assert!(e.contains("unknown module"), "{e}");
    // And it can be added again.
    f.add_approved(src.to_str().unwrap());
    assert!(matches!(f.call(rm(true)), Ok(response::Kind::Ack(_))));
}

#[test]
fn ls_lists_the_built_ins_as_built_in() {
    let mut f = fixture();
    let all = f.ls_all();
    let names: Vec<_> = all.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["git-worktree", "projects"]);
    for m in &all {
        assert!(m.builtin, "{}", m.name);
        assert!(m.enabled, "{}", m.name);
        assert_eq!(m.source, "built-in");
        assert_eq!(m.problem, "");
        assert!(!m.description.is_empty());
        assert!(!m.version.is_empty());
    }
    assert_eq!(all[1].capabilities, ["storage:own", "stamp:project"]);
    assert!(all[0].capabilities.contains(&"exec:git".to_string()));
    // Installed modules follow them.
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &[]);
    f.add_approved(src.to_str().unwrap());
    let all = f.ls_all();
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].name, "k8s");
    assert!(!all[2].builtin);
}

#[test]
fn a_built_in_cannot_be_removed_disabled_updated_or_shadowed() {
    let mut f = fixture();
    for name in ["git-worktree", "projects"] {
        let e = f
            .call(request::Kind::ModuleRemove(ModuleRemove {
                name: name.into(),
                purge: true,
            }))
            .unwrap_err();
        assert!(e.contains("built in"), "{e}");
        let e = f.enable(name, false).unwrap_err();
        assert!(e.contains("built in"), "{e}");
        let e = f.update(name, "").unwrap_err();
        assert!(e.contains("built in"), "{e}");
        // A package of a built-in's name is refused before anything is
        // copied.
        let src = f.src.path().join(name);
        package(&src, name, &[]);
        let e = f.add(src.to_str().unwrap(), "").unwrap_err();
        assert!(e.contains("built-in module's name"), "{e}");
        assert!(!f.modules().join(name).exists());
    }
    assert_eq!(f.ls_all().len(), 2, "both still listed");
}

#[test]
fn modules_come_only_from_the_modules_folder_never_a_repository() {
    let mut f = fixture();
    let repo = f.src.path().join("repo");
    package(&repo.join("mods/k8s"), "k8s", &[]);
    // A repository-local `.fleet/modules` means nothing to fleetd.
    package(&repo.join(".fleet/modules/evil"), "evil", &["exec:*"]);
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "x"]);
    let inside = repo.join("mods/k8s");
    let e = f.add(inside.to_str().unwrap(), "").unwrap_err();
    assert!(e.contains("inside a git repository"), "{e}");
    // A module folder dropped into the modules folder by hand has no
    // record: it is not installed.
    package(&f.modules().join("stray"), "stray", &["exec:*"]);
    assert!(f.ls().is_empty());
    assert!(f.reload("").unwrap().is_empty());
    let e = f.reload("stray").unwrap_err();
    assert!(e.contains("unknown module"), "{e}");
}

/// A user-spawned agent's token.
fn agent_token(user: &mut Connection, dir: &Path) -> String {
    spawned_agent(user, dir).1
}

/// A user-spawned agent's id and token.
fn spawned_agent(user: &mut Connection, dir: &Path) -> (u64, String) {
    let tok = dir.join("token");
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
fn agents_may_not_manage_modules() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &[]);
    f.add_approved(src.to_str().unwrap());
    let token = agent_token(&mut f.user, f.src.path());
    let sock = f.state.path().join("fleetd.sock");
    let mut agent = Connection::unix_as(&sock, "agent", Some(&token)).unwrap();
    let s = src.to_str().unwrap().to_string();
    let name = || "k8s".to_string();
    for kind in [
        request::Kind::ModuleList(ModuleList {}),
        request::Kind::ModuleAdd(ModuleAdd {
            source: s.clone(),
            approve_hash: String::new(),
        }),
        request::Kind::ModuleUpdate(ModuleUpdate {
            name: name(),
            approve_hash: String::new(),
        }),
        request::Kind::ModuleRemove(ModuleRemove {
            name: name(),
            purge: true,
        }),
        request::Kind::ModuleEnable(ModuleEnable { name: name() }),
        request::Kind::ModuleDisable(ModuleDisable { name: name() }),
        request::Kind::ModuleReload(ModuleReload { name: name() }),
    ] {
        let e = agent.call(kind.clone()).unwrap_err();
        assert!(e.is_forbidden(), "{kind:?}: {e}");
        assert!(
            e.to_string().contains("only the user manages modules"),
            "{e}"
        );
    }
    // Nothing changed.
    let ls = f.ls();
    assert_eq!(ls.len(), 1);
    assert!(ls[0].enabled);
    assert!(f.modules().join("k8s").exists());
}

#[test]
fn approval_covers_only_the_content_that_was_shown() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package(&src, "k8s", &["notify"]);
    let s = src.to_str().unwrap().to_string();
    let shown = f.add(&s, "").unwrap();
    // The source changes before the user's yes arrives.
    package(&src, "k8s", &["notify", "exec:*"]);
    let again = f.add(&s, &shown.hash).unwrap();
    assert!(!again.done, "a new plan, not an install");
    assert_eq!(again.capabilities, ["notify", "exec:*"]);
    assert!(f.ls().is_empty());
    assert!(f.add(&s, &again.hash).unwrap().done);
    // An update adding one, approved with a stale hash, changes nothing.
    package(&src, "k8s", &["notify", "exec:*", "spawn"]);
    let up = f.update("k8s", "").unwrap();
    assert_eq!(up.added, ["spawn"]);
    std::fs::write(src.join("notes.txt"), "changed again\n").unwrap();
    let stale = f.update("k8s", &up.hash).unwrap();
    assert!(!stale.done);
    assert_eq!(f.ls()[0].capabilities, ["notify", "exec:*"]);
    assert_eq!(f.ls()[0].hash, again.hash);
}

/// The WASM host crate's test component (ADR 0183 §11).
const FIXTURE_WASM: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fleet-module-host/tests/fixtures/fixture.wasm"
);

/// A package around the test component: `caps`, and `extra` appended to
/// its `module.toml`.
fn wasm_package(dir: &Path, caps: &[&str], extra: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let caps = caps
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        r#"schema = 1
name = "fixture"
version = "0.1.0"
api = "fleet:module@1"

[core]
wasm = "fixture.wasm"
capabilities = [{caps}]

[[core.actions]]
name = "fixture.echo"
callers = ["user", "agents"]
params = [{{ key = "s", kind = "string" }}, {{ key = "n", kind = "int" }}]

[[core.actions]]
name = "fixture.notify"

[[core.actions]]
name = "fixture.message"
params = [{{ key = "agent", kind = "int", required = true }}]

[[core.actions]]
name = "fixture.call"
params = [{{ key = "target", kind = "string", required = true }}]
{extra}"#
    );
    std::fs::write(dir.join("module.toml"), text).unwrap();
    std::fs::copy(FIXTURE_WASM, dir.join("fixture.wasm")).unwrap();
}

impl Fixture {
    fn actions(&mut self) -> Vec<String> {
        match self
            .call(request::Kind::ListActions(ListActions {}))
            .unwrap()
        {
            response::Kind::ActionList(l) => {
                l.actions.into_iter().map(|a: ActionSpec| a.name).collect()
            }
            other => panic!("{other:?}"),
        }
    }

    fn run(&mut self, name: &str, params: Vec<(&str, Value)>) -> Result<Outcome, String> {
        let req = RunAction {
            name: name.into(),
            params: params
                .into_iter()
                .map(|(k, v)| (k.to_string(), ParamValue { value: Some(v) }))
                .collect(),
            cwd: "/".into(),
        };
        match self.call(request::Kind::RunAction(Box::new(req)))? {
            response::Kind::ActionResult(r) => Ok(r.outcome.expect("an outcome")),
            other => panic!("{other:?}"),
        }
    }

    fn user_inbox(&mut self) -> Vec<String> {
        let req = ReadInbox {
            since: None,
            max: 0,
        };
        match self.call(request::Kind::ReadInbox(req)).unwrap() {
            response::Kind::Inbox(i) => i.messages.into_iter().map(|m| m.body).collect(),
            other => panic!("{other:?}"),
        }
    }
}

fn done(outcome: Outcome) -> String {
    match outcome {
        Outcome::Done(d) => d.message,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_installed_wasm_module_runs_through_fleetd() {
    let mut f = fixture();
    let src = f.src.path().join("fixture");
    wasm_package(&src, &["notify", "message", "action:fixture.echo"], "");
    f.add_approved(src.to_str().unwrap());
    let actions = f.actions();
    for a in [
        "fixture.echo",
        "fixture.notify",
        "fixture.message",
        "fixture.call",
    ] {
        assert!(actions.contains(&a.to_string()), "{a}: {actions:?}");
    }

    // Params in, a view out.
    let echo = f
        .run(
            "fixture.echo",
            vec![("s", Value::String("a b;c".into())), ("n", Value::Int(7))],
        )
        .unwrap();
    let Outcome::View(v) = echo else {
        panic!("{echo:?}")
    };
    let Some(view::Kind::Table(t)) = v.kind else {
        panic!("{v:?}")
    };
    let rows: Vec<Vec<String>> = t.rows.into_iter().map(|r| r.cells).collect();
    assert!(
        rows.contains(&vec!["s".into(), "str a b;c".into()]),
        "{rows:?}"
    );
    assert!(rows.contains(&vec!["n".into(), "int 7".into()]), "{rows:?}");
    assert!(
        rows.contains(&vec!["caller".into(), "user".into()]),
        "{rows:?}"
    );

    // notify: the user's mailbox, naming the module.
    assert_eq!(done(f.run("fixture.notify", vec![]).unwrap()), "notified");
    let inbox = f.user_inbox();
    assert!(
        inbox.contains(&"[fixture] hello\nfrom fixture".to_string()),
        "{inbox:?}"
    );

    // message: to an agent's mailbox, as the caller.
    let (id, token) = spawned_agent(&mut f.user, f.src.path());
    let sock = f.state.path().join("fleetd.sock");
    let mut agent = Connection::unix_as(&sock, "agent", Some(&token)).unwrap();
    let sent = f.run("fixture.message", vec![("agent", Value::Int(id as i64))]);
    assert_eq!(done(sent.unwrap()), "sent");
    let got = match agent.call(request::Kind::ReadInbox(ReadInbox {
        since: None,
        max: 0,
    })) {
        Ok(response::Kind::Inbox(i)) => i.messages,
        other => panic!("{other:?}"),
    };
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].body, "hi from fixture");
    assert_eq!(got[0].sender, None, "from the caller, the user");
    // An agent that does not exist is not in the caller's scope.
    let e = f
        .run("fixture.message", vec![("agent", Value::Int(9999))])
        .unwrap_err();
    assert!(e.contains("forbidden"), "{e}");

    // run-action: another action as the caller, with its capability only.
    let nested = f
        .run(
            "fixture.call",
            vec![("target", Value::String("fixture.echo".into()))],
        )
        .unwrap();
    assert!(matches!(nested, Outcome::View(_)), "{nested:?}");
    let e = f
        .run(
            "fixture.call",
            vec![("target", Value::String("projects.ls".into()))],
        )
        .unwrap_err();
    assert!(
        e.contains("forbidden") && e.contains("action:projects.ls"),
        "{e}"
    );
}

#[test]
fn enable_disable_update_and_reload_swap_a_wasm_module() {
    let mut f = fixture();
    let src = f.src.path().join("fixture");
    wasm_package(&src, &[], "");
    f.add_approved(src.to_str().unwrap());
    let echo = |f: &mut Fixture| f.run("fixture.echo", vec![]).map(|_| ());
    echo(&mut f).unwrap();

    f.enable("fixture", false).unwrap();
    assert!(!f.actions().iter().any(|a| a.starts_with("fixture.")));
    assert!(echo(&mut f).unwrap_err().contains("no action"));
    f.enable("fixture", true).unwrap();
    echo(&mut f).unwrap();

    // A reload builds and compiles it again; calls go on.
    let r = f.reload("fixture").unwrap();
    assert_eq!(r[0].problem, "");
    echo(&mut f).unwrap();

    // An update swaps in the new package: a new action of the component.
    wasm_package(
        &src,
        &[],
        "\n[[core.actions]]\nname = \"fixture.outcome\"\n\
         params = [{ key = \"kind\", kind = \"string\", required = true }]\n",
    );
    assert!(f.update("fixture", "").unwrap().done);
    let out = f
        .run(
            "fixture.outcome",
            vec![("kind", Value::String("done".into()))],
        )
        .unwrap();
    assert_eq!(done(out), "all done");
    // A guest error is the call's error.
    let e = f
        .run(
            "fixture.outcome",
            vec![("kind", Value::String("failed".into()))],
        )
        .unwrap_err();
    assert!(e.contains("it broke"), "{e}");
}

/// A package for module `name` shipping role `sre`.
fn package_with_role(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir.join("roles")).unwrap();
    let manifest = format!(
        "schema = 1\nname = \"{name}\"\nversion = \"0.1.0\"\napi = \"fleet:module@1\"\n\
         roles = [\"roles/sre.toml\"]\n"
    );
    std::fs::write(dir.join("module.toml"), manifest).unwrap();
    std::fs::write(
        dir.join("roles/sre.toml"),
        "program = [\"/bin/sh\", \"-c\", \"sleep 600\"]\ninstructions = \"sre.md\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("roles/sre.md"), "Watch the cluster.").unwrap();
}

impl Fixture {
    fn roles(&mut self) -> (Vec<RoleInfo>, Vec<String>) {
        let req = ListRoles {
            from_dir: String::new(),
        };
        match self.call(request::Kind::ListRoles(req)).unwrap() {
            response::Kind::RoleList(l) => (l.roles, l.errors),
            other => panic!("{other:?}"),
        }
    }

    fn role(&mut self, name: &str) -> Result<RoleDetail, String> {
        let req = ShowRole {
            target: Some(show_role::Target::Name(name.into())),
            from_dir: String::new(),
        };
        match self.call(request::Kind::ShowRole(Box::new(req)))? {
            response::Kind::RoleDetail(d) => Ok(*d),
            other => panic!("{other:?}"),
        }
    }

    fn spawn_role(&mut self, name: &str) -> Result<u64, String> {
        let req = SpawnRole {
            role: name.into(),
            cwd: self.src.path().to_string_lossy().into_owned(),
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        match self.call(request::Kind::SpawnRole(Box::new(req)))? {
            response::Kind::Spawned(a) => Ok(a.id),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn an_enabled_modules_roles_are_listed_shown_and_spawned_and_go_when_disabled() {
    let mut f = fixture();
    let src = f.src.path().join("k8s");
    package_with_role(&src, "k8s");
    f.add_approved(src.to_str().unwrap());

    let d = f.role("sre").unwrap();
    let info = d.role.unwrap();
    assert_eq!(info.source(), RoleSource::RoleModule);
    assert_eq!(info.module, "k8s");
    assert_eq!(info.error, "");
    assert_eq!(
        Path::new(&info.path),
        f.modules().join("k8s/roles/sre.toml")
    );
    assert_eq!(d.instructions, "Watch the cluster.");
    let id = f.spawn_role("sre").unwrap();
    let req = ShowRole {
        target: Some(show_role::Target::AgentId(id)),
        from_dir: String::new(),
    };
    let response::Kind::RoleDetail(d) = f.call(request::Kind::ShowRole(Box::new(req))).unwrap()
    else {
        panic!("no detail");
    };
    assert!(!d.changed_since);
    assert_eq!(d.snapshot.unwrap().role.unwrap().module, "k8s");

    f.enable("k8s", false).unwrap();
    let (roles, errors) = f.roles();
    assert!(roles.iter().all(|r| r.source() != RoleSource::RoleModule));
    assert!(errors.is_empty(), "{errors:?}");
    let e = f.role("sre").unwrap_err();
    assert!(e.contains("unknown role"), "{e}");
    assert!(f.spawn_role("sre").is_err());

    f.enable("k8s", true).unwrap();
    assert_eq!(f.role("sre").unwrap().instructions, "Watch the cluster.");

    // Edited in place: nothing the user did not approve is listed or run.
    std::fs::write(f.modules().join("k8s/roles/sre.md"), "Delete the cluster.").unwrap();
    let (roles, errors) = f.roles();
    assert!(roles.iter().all(|r| r.source() != RoleSource::RoleModule));
    assert!(
        errors
            .iter()
            .any(|e| e.starts_with("module k8s: its files changed")),
        "{errors:?}"
    );
    assert!(f.spawn_role("sre").is_err());
}

/// The subprocess host crate's test script (ADR 0184).
const FIXTURE_SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fleet-module-host/tests/fixtures/subprocess/core.py"
);

/// A package around the test script, with `caps`.
fn script_package(dir: &Path, caps: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    let caps = caps
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        r#"schema = 1
name = "script"
version = "0.1.0"
api = "fleet:module@1"

[core]
command = ["./core.py"]
capabilities = [{caps}]

[[core.actions]]
name = "script.pid"

[[core.actions]]
name = "script.message"
params = [{{ key = "agent", kind = "int", required = true }}]

[[core.actions]]
name = "script.exit"
"#
    );
    std::fs::write(dir.join("module.toml"), text).unwrap();
    std::fs::copy(FIXTURE_SCRIPT, dir.join("core.py")).unwrap();
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_dead(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_installed_subprocess_module_runs_through_fleetd() {
    let mut f = fixture();
    let src = f.src.path().join("script");
    script_package(&src, &["message"]);
    f.add_approved(src.to_str().unwrap());
    let actions = f.actions();
    assert!(actions.contains(&"script.pid".to_string()), "{actions:?}");

    // Started on first use; one process serves the calls after.
    let pid = done(f.run("script.pid", vec![]).unwrap());
    assert!(alive(&pid));
    assert_eq!(done(f.run("script.pid", vec![]).unwrap()), pid);

    // Its host calls are the daemon's, as the caller.
    let (id, token) = spawned_agent(&mut f.user, f.src.path());
    let sock = f.state.path().join("fleetd.sock");
    let mut agent = Connection::unix_as(&sock, "agent", Some(&token)).unwrap();
    let sent = f.run("script.message", vec![("agent", Value::Int(id as i64))]);
    assert_eq!(done(sent.unwrap()), "sent");
    let got = match agent.call(request::Kind::ReadInbox(ReadInbox {
        since: None,
        max: 0,
    })) {
        Ok(response::Kind::Inbox(i)) => i.messages,
        other => panic!("{other:?}"),
    };
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].body, "hi from core.py");

    // Disabling it stops its process.
    f.enable("script", false).unwrap();
    wait_dead(&pid);
    f.enable("script", true).unwrap();
    let pid = done(f.run("script.pid", vec![]).unwrap());

    // A process is started only from the files that were approved.
    let installed = f.state.path().join("modules/script/core.py");
    let mut text = std::fs::read_to_string(&installed).unwrap();
    text.push_str("\n# edited in place\n");
    std::fs::write(&installed, text).unwrap();
    Command::new("kill").args(["-9", &pid]).status().unwrap();
    wait_dead(&pid);
    let e = f.run("script.pid", vec![]).unwrap_err();
    assert!(e.contains("changed since it was installed"), "{e}");
}

/// ADR 0196: five faults within ten minutes turn an installed module off,
/// tell the user, and refuse its next call naming why; `fleet module
/// enable` turns it back on with its faults forgiven.
#[test]
fn five_faults_disable_a_module_until_it_is_enabled_again() {
    let mut f = fixture();
    let src = f.src.path().join("script");
    script_package(&src, &[]);
    f.add_approved(src.to_str().unwrap());
    for i in 0..5 {
        let e = f.run("script.exit", vec![]).unwrap_err();
        assert!(e.contains("script.exit faulted"), "fault {i}: {e}");
    }
    let e = f.run("script.pid", vec![]).unwrap_err();
    assert!(
        e.contains("module script was disabled after 5 faults or timeouts"),
        "{e}"
    );
    assert!(e.contains("fleet module enable script"), "{e}");

    // Turned off in the store, and the user is told, off the call's path.
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.ls()[0].enabled {
        assert!(Instant::now() < deadline, "still enabled");
        std::thread::sleep(Duration::from_millis(20));
    }
    let listed = &f.ls()[0];
    assert!(
        listed.problem.contains("disabled after 5 faults"),
        "{listed:?}"
    );
    assert!(!f.actions().iter().any(|a| a.starts_with("script.")));
    let e = f.run("script.pid", vec![]).unwrap_err();
    assert!(e.contains("disabled after 5 faults"), "still says why: {e}");
    let inbox = f.user_inbox();
    assert!(
        inbox
            .iter()
            .any(|m| m.starts_with("[script] module script was disabled after 5 faults")),
        "{inbox:?}"
    );

    f.enable("script", true).unwrap();
    assert_eq!(f.ls()[0].problem, "");
    assert!(f.run("script.pid", vec![]).is_ok());
    // Forgiven: one more fault does not turn it off again.
    f.run("script.exit", vec![]).unwrap_err();
    assert!(f.run("script.pid", vec![]).is_ok());
}
