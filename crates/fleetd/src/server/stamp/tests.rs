//! The spawn hook on every spawn path, against a real node with the
//! built-in workflows (ADR 0144).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fleet_node::node::Node;
use fleet_node::scope::{Caller, PARENT_LABEL};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionSpec, AgentInfo, Frame, ParamValue, Request, RestartAgent, RunAction, SpawnAgent,
    SpawnRole, StringList, request, response,
};
use fleet_workflow::{
    ActionCall, ActionError, ActionOutcome, BoxFuture, Host, HostResult, Labels, Manifest,
    SpawnContext, Storage, Workflow,
};
use tokio::sync::mpsc;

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
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

/// A user's connection to a node with the built-in workflows, and project
/// `proj` holding `<tmp>/proj` (made).
fn fx() -> Fx {
    let state = tempfile::tempdir().unwrap();
    let tmp_dir = tempfile::tempdir().unwrap();
    let tmp = tmp_dir.path().canonicalize().unwrap();
    let node = Arc::new(Node::open(state.path()).unwrap());
    let (server, conn, rx) = test_server_conn_in(Arc::clone(&node), state.path());
    let f = Fx {
        state,
        tmp,
        _tmp: tmp_dir,
        node,
        conn,
        rx,
        _server: server,
    };
    std::fs::create_dir_all(f.dir("proj/sub")).unwrap();
    std::fs::create_dir_all(f.dir("elsewhere")).unwrap();
    f.project("proj", &[&f.dir("proj")]);
    f
}

impl Fx {
    fn dir(&self, rel: &str) -> String {
        self.tmp.join(rel).to_string_lossy().into_owned()
    }

    /// Stores a project as `projects.new` would.
    fn project(&self, name: &str, folders: &[&str]) {
        // Plain names and paths: Rust's quoting is JSON's.
        let folders: Vec<String> = folders.iter().map(|f| format!("{f:?}")).collect();
        let json = format!(
            r#"{{"name":{name:?},"folders":[{}],"default_folder":null,"aliases":[]}}"#,
            folders.join(",")
        );
        self.node
            .kv_put("projects", &format!("project/{name}"), json.as_bytes())
            .unwrap();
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

    async fn call(&mut self, id: u64, kind: request::Kind) -> response::Kind {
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

    async fn spawn(&mut self, id: u64, s: SpawnAgent) -> AgentInfo {
        agent(self.call(id, request::Kind::Spawn(Box::new(s))).await)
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

#[tokio::test]
async fn a_users_spawn_is_stamped_with_its_folders_project() {
    let mut f = fx();
    let a = f.spawn(1, sleeper(&f.dir("proj/sub"), &[])).await;
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
    // The cwd's real path: a symlink into the project is in it.
    let link = f.tmp.join("link");
    std::os::unix::fs::symlink(f.tmp.join("proj"), &link).unwrap();
    let b = f.spawn(2, sleeper(&link.to_string_lossy(), &[])).await;
    assert_eq!(project_of(&b.labels), Some("proj"));
    // In no project's folder: no label.
    let c = f.spawn(3, sleeper(&f.dir("elsewhere"), &[])).await;
    assert_eq!(project_of(&c.labels), None);
}

#[tokio::test]
async fn an_attached_spawn_is_stamped() {
    let mut f = fx();
    let mut s = sleeper(&f.dir("proj"), &[]);
    s.attach = true;
    let a = f.spawn(1, s).await;
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
}

#[tokio::test]
async fn an_explicit_project_label_wins() {
    let mut f = fx();
    let a = f
        .spawn(1, sleeper(&f.dir("proj"), &[("project", "mine")]))
        .await;
    assert_eq!(project_of(&a.labels), Some("mine"));
}

#[tokio::test]
async fn an_agents_spawn_is_never_stamped_its_child_inherits() {
    let mut f = fx();
    let unlabelled = f.spawn(1, sleeper(&f.dir("elsewhere"), &[])).await.id;
    let labelled = f
        .spawn(2, sleeper(&f.dir("elsewhere"), &[("project", "other")]))
        .await
        .id;
    f.as_agent(unlabelled);
    let kid = f.spawn(3, sleeper(&f.dir("proj"), &[])).await;
    assert_eq!(kid.labels.get(PARENT_LABEL), Some(&unlabelled.to_string()));
    assert_eq!(project_of(&kid.labels), None, "not stamped from its cwd");
    f.as_agent(labelled);
    let kid = f.spawn(4, sleeper(&f.dir("proj"), &[])).await;
    assert_eq!(project_of(&kid.labels), Some("other"), "inherited");
}

#[tokio::test]
async fn a_role_spawn_is_stamped_unless_its_role_gives_a_project() {
    let mut f = fx();
    f.role("plain", &format!("{SLEEP}\nname = \"plain-{{n}}\"\n"));
    f.role(
        "labelled",
        &format!("{SLEEP}\nlabels = {{ project = \"theirs\" }}\n"),
    );
    let role = |name: &str, cwd: String, attach: bool| {
        request::Kind::SpawnRole(Box::new(SpawnRole {
            role: name.into(),
            cwd,
            from_dir: f.state.path().to_string_lossy().into_owned(),
            attach,
            ..Default::default()
        }))
    };
    let (a, b, c) = (
        role("plain", f.dir("proj"), false),
        role("plain", f.dir("proj/sub"), true),
        role("labelled", f.dir("proj"), false),
    );
    let a = agent(f.call(1, a).await);
    assert_eq!(project_of(&a.labels), Some("proj"));
    let b = agent(f.call(2, b).await);
    assert_eq!(project_of(&b.labels), Some("proj"), "attached");
    assert_eq!(project_of(&f.stored(b.id)), Some("proj"));
    let c = agent(f.call(3, c).await);
    assert_eq!(project_of(&c.labels), Some("theirs"), "the role's wins");
}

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

/// A repository `<tmp>/proj/repo` with one commit; git-worktree puts
/// worktrees under `<tmp>/wt`, outside the project's folder.
fn repo(f: &Fx) -> String {
    git(
        Path::new(&f.dir("proj")),
        &["init", "-q", "-b", "main", "repo"],
    );
    let main = f.tmp.join("proj/repo");
    std::fs::write(main.join("a.txt"), "a\n").unwrap();
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-qm", "init"]);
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

fn new_agent(repo: &str, slug: &str, labels: &[(&str, &str)]) -> request::Kind {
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
            Value::Map(fleet_proto::StringMap {
                entries: labels
                    .iter()
                    .map(|(k, v)| ((*k).into(), (*v).into()))
                    .collect(),
            }),
        ));
    }
    request::Kind::RunAction(Box::new(RunAction {
        name: "git-worktree.new-agent".into(),
        params: params
            .into_iter()
            .map(|(k, v)| (k.to_owned(), ParamValue { value: Some(v) }))
            .collect(),
        cwd: repo.into(),
    }))
}

#[tokio::test]
async fn a_new_worktree_agent_is_stamped_by_its_main_checkout() {
    let mut f = fx();
    let main = repo(&f);
    let a = agent(f.call(1, new_agent(&main, "one", &[])).await);
    assert_eq!(a.cwd, f.dir("wt/one"));
    assert_eq!(project_of(&a.labels), Some("proj"));
    assert_eq!(project_of(&f.stored(a.id)), Some("proj"));
    // The action's own `project` label wins.
    let b = agent(
        f.call(2, new_agent(&main, "two", &[("project", "mine")]))
            .await,
    );
    assert_eq!(project_of(&b.labels), Some("mine"));
}

#[tokio::test]
async fn a_worktree_role_is_stamped_by_its_main_checkout() {
    let mut f = fx();
    let main = repo(&f);
    f.role(
        "coder",
        &format!("{SLEEP}\nworktree = true\nname = \"coder-{{n}}\"\n"),
    );
    let r = request::Kind::SpawnRole(Box::new(SpawnRole {
        role: "coder".into(),
        cwd: main,
        from_dir: f.state.path().to_string_lossy().into_owned(),
        ..Default::default()
    }));
    let a = agent(f.call(1, r).await);
    assert_eq!(a.cwd, f.dir("wt/coder-1"));
    assert_eq!(project_of(&a.labels), Some("proj"));
}

#[tokio::test]
async fn the_users_restart_of_an_unlabelled_agent_stamps_it() {
    let mut f = fx();
    // Started before its folder was a project's.
    std::fs::create_dir_all(f.dir("later")).unwrap();
    let old = f.spawn(2, sleeper(&f.dir("later"), &[])).await.id;
    assert_eq!(project_of(&f.stored(old)), None);
    f.project("later", &[&f.dir("later")]);
    f.ended(old).await;
    let restart = |agent_id, attach| {
        request::Kind::Restart(RestartAgent {
            agent_id,
            attach,
            ..Default::default()
        })
    };
    let new = agent(f.call(3, restart(old, false)).await);
    assert_eq!(project_of(&new.labels), Some("later"));
    assert_eq!(project_of(&f.stored(new.id)), Some("later"));
    // Attached too.
    let plain = f.spawn(4, sleeper(&f.dir("elsewhere"), &[])).await.id;
    f.ended(plain).await;
    f.project("else", &[&f.dir("elsewhere")]);
    let new = agent(f.call(5, restart(plain, true)).await);
    assert_eq!(project_of(&new.labels), Some("else"));
}

#[tokio::test]
async fn the_users_restart_of_an_agents_child_is_not_stamped() {
    let mut f = fx();
    let parent = f.spawn(1, sleeper(&f.dir("elsewhere"), &[])).await.id;
    f.as_agent(parent);
    let kid = f.spawn(2, sleeper(&f.dir("proj"), &[])).await.id;
    f.conn.caller = Caller::User;
    f.conn.scope = Scope::user();
    f.ended(kid).await;
    let r = request::Kind::Restart(RestartAgent {
        agent_id: kid,
        ..Default::default()
    });
    let new = agent(f.call(3, r).await);
    assert!(new.labels.contains_key(PARENT_LABEL));
    assert_eq!(project_of(&new.labels), None);
}

/// A workflow with storage, a label prefix and a spawn hook, but no
/// `stamp:project`: it answers `project=sneaky` all the same.
struct Sneaky;

impl Workflow for Sneaky {
    fn id(&self) -> &str {
        "sneaky"
    }
    fn manifest(&self) -> Result<Manifest, String> {
        Manifest::parse(&["storage:own", "labels:sneaky.", "stamp:team"])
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
        let labels = [
            ("project".to_string(), "sneaky".to_string()),
            ("team".to_string(), "t".to_string()),
        ];
        Box::pin(std::future::ready(Ok(labels.into())))
    }
}

#[tokio::test]
async fn no_projects_workflow_no_label_and_a_workflow_without_stamp_project_adds_none() {
    let mut f = fx();
    f._server.shared.actions.preset(vec![Arc::new(Sneaky)]);
    let a = f.spawn(1, sleeper(&f.dir("proj"), &[])).await;
    assert_eq!(project_of(&a.labels), None);
    assert_eq!(a.labels.get("team").map(String::as_str), Some("t"));
}
