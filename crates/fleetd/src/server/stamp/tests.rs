//! The spawn hook on every spawn path, against a real node with the
//! built-in workflows (ADR 0144).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fleet_node::node::{MAX_LABELS, Node};
use fleet_node::scope::{Caller, PARENT_LABEL, Quotas};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionSpec, AgentInfo, Frame, ParamValue, PendingSpawn, Request, RestartAgent, RunAction,
    SetLabels, SpawnAgent, SpawnRole, StringList, StringMap, request, response,
};
use fleet_workflow::{
    ActionCall, ActionError, ActionOutcome, BoxFuture, Host, HostResult, Labels, Manifest,
    SpawnContext, Storage, Workflow,
};
use tokio::sync::mpsc;

use crate::approval;
use crate::scope::Scope;
use crate::server::tests::{next_response, test_server_conn_in};
use crate::server::{Connection, Server};

const SLEEP: &str = r#"program = ["/bin/sh", "-c", "exec sleep 600"]"#;

struct Fx {
    state: tempfile::TempDir,
    /// A real path: what folders are stored as.
    tmp: PathBuf,
    _tmp: tempfile::TempDir,
    node: Arc<Node>,
    conn: Connection,
    rx: mpsc::Receiver<Frame>,
    _server: Server,
    next_id: u64,
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

/// A user's connection to a node with the built-in workflows, and project
/// `proj` holding `<tmp>/proj` (made, as is `<tmp>/elsewhere`).
async fn fx() -> Fx {
    fx_with(Quotas::default()).await
}

async fn fx_with(quotas: Quotas) -> Fx {
    let state = tempfile::tempdir().unwrap();
    let tmp_dir = tempfile::tempdir().unwrap();
    let tmp = tmp_dir.path().canonicalize().unwrap();
    let node = Arc::new(Node::open(state.path()).unwrap().with_quotas(quotas));
    let (server, conn, rx) = test_server_conn_in(Arc::clone(&node), state.path());
    let mut f = Fx {
        state,
        tmp,
        _tmp: tmp_dir,
        node,
        conn,
        rx,
        _server: server,
        next_id: 0,
    };
    std::fs::create_dir_all(f.dir("proj/sub")).unwrap();
    std::fs::create_dir_all(f.dir("elsewhere")).unwrap();
    f.project("proj", &[&f.dir("proj")]).await;
    f
}

impl Fx {
    fn dir(&self, rel: &str) -> String {
        self.tmp.join(rel).to_string_lossy().into_owned()
    }

    /// Makes a project with `projects.new`, as the user.
    async fn project(&mut self, name: &str, folders: &[&str]) {
        let caller = self.conn.caller;
        self.as_user();
        let params = [
            ("name", Value::String(name.into())),
            (
                "folders",
                Value::List(StringList {
                    items: folders.iter().map(|f| (*f).to_owned()).collect(),
                }),
            ),
        ];
        let r = self.call(run_req("projects.new", "/", params.into())).await;
        assert!(matches!(r, response::Kind::ActionResult(_)), "{r:?}");
        if let Caller::Agent(a) = caller {
            self.as_agent(a);
        }
    }

    fn role(&self, name: &str, body: &str) {
        let dir = self.state.path().join("roles");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.toml")), body).unwrap();
    }

    fn as_agent(&mut self, a: u64) {
        self.conn.caller = Caller::Agent(a);
        self.conn.scope = Scope::new(&self.node, self.conn.caller, self.node.reach(a).unwrap());
    }

    fn as_user(&mut self) {
        self.conn.caller = Caller::User;
        self.conn.scope = Scope::user();
    }

    async fn call(&mut self, kind: request::Kind) -> response::Kind {
        self.next_id += 1;
        let id = self.next_id;
        assert!(
            self.conn
                .handle(Request {
                    id,
                    kind: Some(kind)
                })
                .await
        );
        let r = next_response(&mut self.rx).await;
        assert_eq!(r.id, id);
        r.kind.unwrap()
    }

    async fn spawn(&mut self, s: SpawnAgent) -> AgentInfo {
        agent(self.call(request::Kind::Spawn(Box::new(s))).await)
    }

    async fn restart(&mut self, agent_id: u64, attach: bool) -> AgentInfo {
        let r = request::Kind::Restart(RestartAgent {
            agent_id,
            attach,
            ..Default::default()
        });
        agent(self.call(r).await)
    }

    fn role_req(&self, name: &str, cwd: String) -> SpawnRole {
        SpawnRole {
            role: name.into(),
            cwd,
            from_dir: self.state.path().to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    /// The agent's labels as the node stores them.
    fn stored(&self, id: u64) -> Labels {
        let all = self.node.list().unwrap();
        all.into_iter().find(|a| a.id == id).unwrap().labels
    }

    async fn ended(&self, id: u64) {
        self.node.kill(id).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.node.exit_code(id).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "agent {id} never ended"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

fn run_req(name: &str, cwd: &str, params: Vec<(&str, Value)>) -> request::Kind {
    request::Kind::RunAction(Box::new(RunAction {
        name: name.into(),
        params: params
            .into_iter()
            .map(|(k, v)| (k.to_owned(), ParamValue { value: Some(v) }))
            .collect(),
        cwd: cwd.into(),
    }))
}

fn sleeper(cwd: &str, labels: &[(&str, &str)]) -> SpawnAgent {
    SpawnAgent {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "exec sleep 600".into()],
        cwd: cwd.into(),
        labels: labels
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        ..Default::default()
    }
}

/// `n` labels `l0`…: filler up to a limit.
fn many(n: usize) -> Labels {
    (0..n).map(|i| (format!("l{i}"), "x".to_owned())).collect()
}

fn agent(kind: response::Kind) -> AgentInfo {
    match kind {
        response::Kind::Spawned(a) => *a,
        response::Kind::SpawnedAttached(s) => s.agent.unwrap(),
        response::Kind::Restarted(r) => r.agent.unwrap(),
        response::Kind::ActionResult(r) => match r.outcome {
            Some(Outcome::Spawned(s)) => s.agent.unwrap(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn project_of(labels: &Labels) -> Option<&str> {
    labels.get("project").map(String::as_str)
}

// ---- the user's spawns ----------------------------------------------------

#[tokio::test]
async fn a_users_spawn_is_stamped_with_its_folders_project() {
    let mut f = fx().await;
    let a = f.spawn(sleeper(&f.dir("proj/sub"), &[])).await;
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
    // The cwd's real path: a symlink into the project is in it.
    let link = f.tmp.join("link");
    std::os::unix::fs::symlink(f.tmp.join("proj"), &link).unwrap();
    let b = f.spawn(sleeper(&link.to_string_lossy(), &[])).await;
    assert_eq!(project_of(&b.labels), Some("proj"));
    // In no project's folder: no label.
    let c = f.spawn(sleeper(&f.dir("elsewhere"), &[])).await;
    assert_eq!(project_of(&c.labels), None);
}

#[tokio::test]
async fn an_attached_spawn_is_stamped() {
    let mut f = fx().await;
    let mut s = sleeper(&f.dir("proj"), &[]);
    s.attach = true;
    let a = f.spawn(s).await;
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
}

#[tokio::test]
async fn an_explicit_project_label_wins() {
    let mut f = fx().await;
    let a = f
        .spawn(sleeper(&f.dir("proj"), &[("project", "mine")]))
        .await;
    assert_eq!(project_of(&a.labels), Some("mine"));
}

#[tokio::test]
async fn a_role_spawn_is_stamped_unless_its_role_gives_a_project() {
    let mut f = fx().await;
    f.role("plain", &format!("{SLEEP}\nname = \"plain-{{n}}\"\n"));
    f.role(
        "labelled",
        &format!("{SLEEP}\nlabels = {{ project = \"theirs\" }}\n"),
    );
    let a = f.role_req("plain", f.dir("proj"));
    let a = agent(f.call(request::Kind::SpawnRole(Box::new(a))).await);
    assert_eq!(project_of(&a.labels), Some("proj"));
    let mut b = f.role_req("plain", f.dir("proj/sub"));
    b.attach = true;
    let b = agent(f.call(request::Kind::SpawnRole(Box::new(b))).await);
    assert_eq!(project_of(&b.labels), Some("proj"), "attached");
    assert_eq!(project_of(&f.stored(b.id)), Some("proj"));
    let c = f.role_req("labelled", f.dir("proj"));
    let c = agent(f.call(request::Kind::SpawnRole(Box::new(c))).await);
    assert_eq!(project_of(&c.labels), Some("theirs"), "the role's wins");
}

// ---- worktrees --------------------------------------------------------------

fn git(cwd: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository `<tmp>/<at>` with one commit.
fn commit_repo(f: &Fx, at: &str) -> PathBuf {
    let main = f.tmp.join(at);
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join("a.txt"), "a\n").unwrap();
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-qm", "init"]);
    main
}

/// A repository `<tmp>/proj/repo` with one commit; git-worktree puts
/// worktrees under `<tmp>/wt`, outside the project's folder.
fn repo(f: &Fx) -> String {
    let main = commit_repo(f, "proj/repo");
    std::fs::write(
        f.state.path().join("config.toml"),
        format!(
            "[workflows.git-worktree]\nroot = \"{}/wt\"\nfetch_base = false\n",
            f.tmp.display()
        ),
    )
    .unwrap();
    main.to_string_lossy().into_owned()
}

fn new_agent(repo: &str, slug: &str, labels: &Labels) -> request::Kind {
    let mut params = vec![
        ("slug", Value::String(slug.into())),
        (
            "command",
            Value::List(StringList {
                items: vec!["/bin/sh".into(), "-c".into(), "exec sleep 600".into()],
            }),
        ),
        ("repo", Value::String(repo.into())),
    ];
    if !labels.is_empty() {
        params.push((
            "labels",
            Value::Map(StringMap {
                entries: labels.clone(),
            }),
        ));
    }
    run_req("git-worktree.new-agent", repo, params)
}

#[tokio::test]
async fn a_new_worktree_agent_is_stamped_by_its_main_checkout() {
    let mut f = fx().await;
    let main = repo(&f);
    let a = agent(f.call(new_agent(&main, "one", &Labels::new())).await);
    assert_eq!(a.cwd, f.dir("wt/one"));
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
    // The action's own `project` label wins.
    let mine: Labels = [("project".to_string(), "mine".to_string())].into();
    let b = agent(f.call(new_agent(&main, "two", &mine)).await);
    assert_eq!(project_of(&b.labels), Some("mine"));
}

#[tokio::test]
async fn a_worktree_role_is_stamped_by_its_main_checkout() {
    let mut f = fx().await;
    let main = repo(&f);
    f.role(
        "coder",
        &format!("{SLEEP}\nworktree = true\nname = \"coder-{{n}}\"\n"),
    );
    let r = f.role_req("coder", main);
    let a = agent(f.call(request::Kind::SpawnRole(Box::new(r))).await);
    assert_eq!(a.cwd, f.dir("wt/coder-1"));
    assert_eq!(project_of(&a.labels), Some("proj"));
}

#[tokio::test]
async fn a_bare_repositorys_worktree_has_no_main_checkout_to_place_it() {
    let mut f = fx().await;
    let src = commit_repo(&f, "src");
    git(
        &f.tmp,
        &[
            "clone",
            "-q",
            "--bare",
            &src.to_string_lossy(),
            "proj/bare.git",
        ],
    );
    let bare = f.tmp.join("proj/bare.git");
    let wt = f.dir("elsewhere/bwt");
    git(&bare, &["worktree", "add", "-q", &wt, "main"]);
    let a = f.spawn(sleeper(&wt, &[])).await;
    assert_eq!(project_of(&a.labels), None, "its repository is bare");
    let b = f.spawn(sleeper(&bare.to_string_lossy(), &[])).await;
    assert_eq!(project_of(&b.labels), Some("proj"), "by its own folder");
}

// ---- callers ----------------------------------------------------------------

#[tokio::test]
async fn an_agents_spawns_are_never_stamped_its_children_inherit() {
    let mut f = fx().await;
    let main = repo(&f);
    f.role("plain", SLEEP);
    f.role(
        "coder",
        &format!("{SLEEP}\nworktree = true\nname = \"coder-{{n}}\"\n"),
    );
    let unlabelled = f.spawn(sleeper(&f.dir("elsewhere"), &[])).await.id;
    let labelled = f
        .spawn(sleeper(&f.dir("elsewhere"), &[("project", "other")]))
        .await
        .id;
    f.as_agent(unlabelled);
    let kids = [
        f.spawn(sleeper(&f.dir("proj"), &[])).await,
        agent(
            f.call(request::Kind::SpawnRole(Box::new(
                f.role_req("plain", f.dir("proj")),
            )))
            .await,
        ),
        agent(
            f.call(request::Kind::SpawnRole(Box::new(
                f.role_req("coder", main.clone()),
            )))
            .await,
        ),
        agent(f.call(new_agent(&main, "kid", &Labels::new())).await),
    ];
    for kid in &kids {
        assert_eq!(kid.labels.get(PARENT_LABEL), Some(&unlabelled.to_string()));
        assert_eq!(project_of(&kid.labels), None, "not stamped: {kid:?}");
    }
    // Its restart of its child is not stamped either.
    f.ended(kids[0].id).await;
    let again = f.restart(kids[0].id, false).await;
    assert_eq!(project_of(&again.labels), None);
    f.as_agent(labelled);
    let kid = f.spawn(sleeper(&f.dir("proj"), &[])).await;
    assert_eq!(project_of(&kid.labels), Some("other"), "inherited");
}

async fn wait_pending(node: &Node) -> PendingSpawn {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(p) = node.approvals().list().pop() {
            return p;
        }
        assert!(std::time::Instant::now() < deadline, "nothing pending");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn an_agents_role_spawn_after_approval_is_not_stamped() {
    let mut f = fx_with(Quotas {
        spawn_approval: true,
        ..Default::default()
    })
    .await;
    f.role("plain", SLEEP);
    let a = f.spawn(sleeper(&f.dir("elsewhere"), &[])).await.id;
    f.as_agent(a);
    let (approved_tx, mut approved_rx) = mpsc::unbounded_channel();
    f.conn.approved_tx = approved_tx;
    let r = f.role_req("plain", f.dir("proj"));
    assert!(
        f.conn
            .handle(Request {
                id: 100,
                kind: Some(request::Kind::SpawnRole(Box::new(r))),
            })
            .await
    );
    let pending = wait_pending(&f.node).await;
    f.node.approvals().decide(pending.id, true).unwrap();
    let approval::Approved { req, expected } = approved_rx.recv().await.unwrap();
    f.conn.approved.insert(req.id);
    f.conn.role_expected.insert(req.id, expected.unwrap());
    assert!(f.conn.handle(req).await);
    let kid = agent(next_response(&mut f.rx).await.kind.unwrap());
    assert_eq!(kid.labels.get(PARENT_LABEL), Some(&a.to_string()));
    assert_eq!(project_of(&kid.labels), None);
}

#[tokio::test]
async fn root_shells_and_unknown_tokens_are_the_user_and_get_stamped() {
    let mut f = fx().await;
    let token_file = f.tmp.join("token");
    let shell = SpawnAgent {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "printf %s \"$FLEET_AGENT_TOKEN\" > {}; exec sleep 600",
                token_file.display()
            ),
        ],
        cwd: f.dir("elsewhere"),
        labels: [("kind".to_string(), "shell".to_string())].into(),
        ..Default::default()
    };
    f.spawn(shell).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let token = loop {
        match std::fs::read_to_string(&token_file) {
            Ok(t) if !t.is_empty() => break t,
            _ => {
                assert!(std::time::Instant::now() < deadline, "no token");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    for token in [token.as_str(), "not-a-token"] {
        let caller = f.node.resolve_caller(None, Some(token)).unwrap();
        assert_eq!(caller, Caller::User, "{token}");
        f.conn.caller = caller;
        let a = f.spawn(sleeper(&f.dir("proj"), &[])).await;
        assert_eq!(project_of(&a.labels), Some("proj"));
        assert!(!a.labels.contains_key(PARENT_LABEL));
    }
}

// ---- restarts ---------------------------------------------------------------

#[tokio::test]
async fn a_restart_keeps_the_labels_as_they_are() {
    let mut f = fx().await;
    // Started before its folder was a project's: the restart does not
    // stamp it (attached or not).
    std::fs::create_dir_all(f.dir("later")).unwrap();
    let old = f.spawn(sleeper(&f.dir("later"), &[])).await.id;
    f.project("later", &[&f.dir("later")]).await;
    f.ended(old).await;
    let new = f.restart(old, false).await;
    assert_eq!(project_of(&new.labels), None);
    assert_eq!(project_of(&f.stored(new.id)), None);
    f.ended(new.id).await;
    let new = f.restart(new.id, true).await;
    assert_eq!(project_of(&new.labels), None);
    // The user took one out of its project on purpose: it stays out.
    let a = f.spawn(sleeper(&f.dir("proj"), &[])).await.id;
    let unlabel = request::Kind::SetLabels(SetLabels {
        agent_id: a,
        set: Default::default(),
        remove: vec!["project".into()],
    });
    assert!(matches!(f.call(unlabel).await, response::Kind::Ack(_)));
    f.ended(a).await;
    let a = f.restart(a, false).await;
    assert_eq!(project_of(&a.labels), None);
    // A labelled one keeps its label.
    let b = f.spawn(sleeper(&f.dir("proj"), &[])).await.id;
    f.ended(b).await;
    assert_eq!(project_of(&f.restart(b, false).await.labels), Some("proj"));
}

// ---- never failing a spawn --------------------------------------------------

#[tokio::test]
async fn a_spawn_at_the_label_limit_is_not_stamped_and_still_starts() {
    let mut f = fx().await;
    let mut full = sleeper(&f.dir("proj"), &[]);
    full.labels = many(MAX_LABELS);
    let a = f.spawn(full).await;
    assert_eq!(project_of(&a.labels), None);
    assert_eq!(a.labels.len(), MAX_LABELS);
    let mut room = sleeper(&f.dir("proj"), &[]);
    room.labels = many(MAX_LABELS - 1);
    let b = f.spawn(room).await;
    assert_eq!(project_of(&b.labels), Some("proj"), "one left: it fits");
    assert_eq!(b.labels.len(), MAX_LABELS);
}

#[tokio::test]
async fn a_worktree_spawn_near_the_label_limit_still_starts() {
    let mut f = fx().await;
    let main = repo(&f);
    // git-worktree adds git.repo, git.worktree and git.base.
    let full = many(MAX_LABELS - 3);
    let a = agent(f.call(new_agent(&main, "full", &full)).await);
    assert_eq!(project_of(&a.labels), None);
    assert_eq!(a.labels.len(), MAX_LABELS);
    let room = many(MAX_LABELS - 4);
    let b = agent(f.call(new_agent(&main, "room", &room)).await);
    assert_eq!(project_of(&b.labels), Some("proj"));
}

#[tokio::test]
async fn empty_and_missing_cwds() {
    let mut f = fx().await;
    // Empty: the daemon's own working directory, as the node starts it.
    let here = std::env::current_dir()
        .unwrap()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    f.project("here", &[&here]).await;
    let a = f.spawn(sleeper("", &[])).await;
    assert_eq!(project_of(&a.labels), Some("here"));
    // Missing: the hook never changes what the spawn itself does.
    for (cwd, stamped) in [
        (f.dir("proj/missing"), Some("proj")),
        (f.dir("proj/missing/../sub"), None),
    ] {
        let with_hook = f
            .call(request::Kind::Spawn(Box::new(sleeper(&cwd, &[]))))
            .await;
        let labelled = sleeper(&cwd, &[("project", "given")]);
        let without = f.call(request::Kind::Spawn(Box::new(labelled))).await;
        match (with_hook, without) {
            (response::Kind::Spawned(a), response::Kind::Spawned(_)) => {
                assert_eq!(project_of(&a.labels), stamped, "{cwd}");
            }
            (response::Kind::Error(a), response::Kind::Error(b)) => {
                assert_eq!(a.message, b.message, "{cwd}");
            }
            other => panic!("{cwd}: {other:?}"),
        }
    }
}

/// How [`Hook`]'s spawn hook misbehaves.
#[derive(Clone, Copy)]
enum Mode {
    /// Answers `project=sneaky` without `stamp:project`.
    Undeclared,
    Fails,
    Panics,
    /// Never answers.
    Pending,
    /// Answers a value longer than a label may be.
    TooLong,
}

struct Hook(Mode);

impl Workflow for Hook {
    fn id(&self) -> &str {
        "hook"
    }
    fn manifest(&self) -> Result<Manifest, String> {
        match self.0 {
            Mode::Undeclared => Manifest::parse(&["storage:own", "labels:sneaky."]),
            _ => Manifest::parse(&["stamp:project"]),
        }
    }
    fn actions(&self) -> Vec<ActionSpec> {
        Vec::new()
    }
    fn run<'a>(
        &'a self,
        _host: &'a dyn Host,
        _call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async { Err(ActionError::invalid("none")) })
    }
    fn spawn_labels<'a>(
        &'a self,
        _storage: &'a dyn Storage,
        _spawn: &'a SpawnContext,
    ) -> BoxFuture<'a, HostResult<Labels>> {
        let project = |v: String| Ok([("project".to_string(), v)].into());
        match self.0 {
            Mode::Undeclared => Box::pin(std::future::ready(project("sneaky".into()))),
            Mode::Fails => Box::pin(std::future::ready(Err(ActionError::failed("broken")))),
            Mode::Panics => panic!("a broken hook"),
            Mode::Pending => Box::pin(std::future::pending()),
            Mode::TooLong => Box::pin(std::future::ready(project("x".repeat(257)))),
        }
    }
}

/// A user's spawn in a folder of project `proj` on a node whose only
/// workflows are `workflows`.
async fn spawn_with(workflows: Vec<Arc<dyn Workflow>>) -> AgentInfo {
    let state = tempfile::tempdir().unwrap();
    let node = Arc::new(Node::open(state.path()).unwrap());
    let (server, mut conn, mut rx) = test_server_conn_in(Arc::clone(&node), state.path());
    server.shared.actions.preset(workflows);
    let dir = state.path().canonicalize().unwrap();
    let json = format!(
        r#"{{"name":"proj","folders":[{:?}],"default_folder":null,"aliases":[]}}"#,
        dir.to_string_lossy()
    );
    node.kv_put("projects", "project/proj", json.as_bytes())
        .unwrap();
    let spawn = sleeper(&dir.to_string_lossy(), &[]);
    let req = Request {
        id: 1,
        kind: Some(request::Kind::Spawn(Box::new(spawn))),
    };
    assert!(conn.handle(req).await);
    let a = agent(next_response(&mut rx).await.kind.unwrap());
    node.shutdown();
    a
}

#[tokio::test]
async fn a_broken_or_undeclared_hook_never_stamps_nor_fails_a_spawn() {
    for mode in [
        Mode::Undeclared,
        Mode::Fails,
        Mode::Panics,
        Mode::Pending,
        Mode::TooLong,
    ] {
        let a = spawn_with(vec![Arc::new(Hook(mode))]).await;
        assert_eq!(project_of(&a.labels), None);
    }
}

#[tokio::test]
async fn no_projects_workflow_no_label() {
    let a = spawn_with(Vec::new()).await;
    assert_eq!(project_of(&a.labels), None);
    // The same stored project, with the projects workflow: stamped.
    let projects = fleet_workflow::projects::Projects::on_this_host();
    let a = spawn_with(vec![Arc::new(projects)]).await;
    assert_eq!(project_of(&a.labels), Some("proj"));
}
