//! `fleet mcp` end to end (ADR 0188): an agent runs the real `fleet mcp`
//! against a real `fleetd`, inside its session, and its tools are the
//! actions open to agents, called as that agent.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

fn fleetd_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["build", "-p", "fleetd", "--message-format=short"]);
        if !cfg!(debug_assertions) {
            cmd.arg("--release");
        }
        assert!(cmd.status().expect("cargo build").success());
        let fleet = Path::new(env!("CARGO_BIN_EXE_fleet"));
        fleet.parent().unwrap().join("fleetd")
    })
}

const FLEET: &str = env!("CARGO_BIN_EXE_fleet");

struct Daemon {
    child: Child,
    dir: TempDir,
}

impl Daemon {
    /// A daemon on a fresh state dir, with `config` as its `config.toml`.
    /// `{state}` in `config` is the state dir.
    fn start(config: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let state = dir.path().canonicalize().unwrap();
        let config = config.replace("{state}", &state.display().to_string());
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        let child = Command::new(fleetd_bin())
            .env("FLEETD_LOGIN_ENV", "off")
            .arg("--state-dir")
            .arg(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fleetd");
        let sock = dir.path().join("fleetd.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(Instant::now() < deadline, "daemon not ready within 5s");
            std::thread::sleep(Duration::from_millis(5));
        }
        Daemon { child, dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `fleet` run by the test: the user (no token, no agent's session).
    fn fleet(&self, args: &[&str], stdin: &str) -> Output {
        use std::io::Write;
        let mut child = Command::new(FLEET)
            .env_remove("FLEET_AGENT_TOKEN")
            .arg("--state-dir")
            .arg(self.dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run fleet");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// Writes `body` as script `name` (with `$F` the fleet command and `$S`
    /// the state dir) and returns its path.
    fn script(&self, name: &str, body: &str) -> String {
        let path = self.path(name);
        let text = format!(
            "F='{FLEET} --state-dir {dir}'\nS='{dir}'\n{body}\n",
            dir = self.dir.path().display()
        );
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    /// Waits for file `name` and returns its contents.
    fn read(&self, name: &str) -> String {
        let path = self.path(name);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(s) = std::fs::read_to_string(&path) {
                return s;
            }
            assert!(Instant::now() < deadline, "{name} never appeared");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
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

fn requests(calls: &[Value]) -> String {
    let mut lines = vec![
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    ];
    lines.extend(calls.iter().cloned());
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn tool_call(id: u64, name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
           "params":{"name":name,"arguments":args}})
}

/// The answers by id.
fn answers(out: &str) -> std::collections::BTreeMap<u64, Value> {
    out.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .map(|v| (v["id"].as_u64().unwrap(), v))
        .collect()
}

fn tool_names(list: &Value) -> Vec<String> {
    list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn an_agents_tools_are_the_actions_open_to_agents_called_as_that_agent() {
    // No agent may start a child here; the user may. Worktrees stay in the
    // state dir.
    let d = Daemon::start(
        "[node]\nmax_children = 0\n\
         [modules.git-worktree]\nroot = \"{state}/wt\"\nfetch_base = false\n",
    );
    let root = d.dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q", "-b", "main", "repo"]);
    let repo = root.join("repo");
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "init"]);
    let repo = repo.display().to_string();

    // The user's agent, outside the MCP agent's reach.
    let other = d.fleet(&["spawn", "--", "sleep", "600"], "");
    assert!(other.status.success(), "{other:?}");
    let other = String::from_utf8_lossy(&other.stdout).trim().to_owned();

    let input = requests(&[
        tool_call(2, "projects.ls", json!({})),
        // The user's only: not a tool.
        tool_call(3, "projects.new", json!({"name":"x","folders":[repo]})),
        // Open to agents, but this agent's quota refuses the spawn.
        tool_call(
            4,
            "git-worktree.new-agent",
            json!({"slug":"w","command":["sleep","600"],"repo":repo}),
        ),
        // Its scope: another agent is not there to name.
        tool_call(5, "git-worktree.diff", json!({"agent": other})),
    ]);
    std::fs::write(d.path("mcp.in"), &input).unwrap();
    let agent = d.script(
        "agent.sh",
        "$F mcp < $S/mcp.in > $S/mcp.out.tmp 2> $S/mcp.err; echo $? > $S/mcp.code.tmp\n\
         mv $S/mcp.out.tmp $S/mcp.out; mv $S/mcp.code.tmp $S/mcp.code\n\
         exec sleep 600",
    );
    let spawned = d.fleet(&["spawn", "--", "sh", &agent], "");
    assert!(spawned.status.success(), "{spawned:?}");

    assert_eq!(d.read("mcp.code").trim(), "0", "{}", d.read("mcp.err"));
    let a = answers(&d.read("mcp.out"));
    assert_eq!(a[&0]["result"]["serverInfo"]["name"], "fleet");
    let names = tool_names(&a[&1]);
    for open in ["projects.ls", "git-worktree.new-agent", "git-worktree.diff"] {
        assert!(names.contains(&open.to_string()), "{names:?}");
    }
    for user_only in ["projects.new", "git-worktree.prune"] {
        assert!(!names.contains(&user_only.to_string()), "{names:?}");
    }
    assert_eq!(a[&2]["result"]["isError"], false, "{}", a[&2]);
    assert_eq!(a[&3]["error"]["code"], -32602, "{}", a[&3]);
    assert_eq!(a[&4]["result"]["isError"], true, "{}", a[&4]);
    let refused = a[&4]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refused.contains("max_children"), "{refused}");
    assert_eq!(a[&5]["result"]["isError"], true, "{}", a[&5]);
    let unseen = a[&5]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        unseen.starts_with("forbidden:") && unseen.contains("not a descendant"),
        "{unseen}"
    );

    // The user's own `fleet mcp` lists the same tools: user-only actions are
    // never tools. The user's quota does not apply, so the spawn goes.
    let out = d.fleet(
        &["mcp"],
        &requests(&[tool_call(
            4,
            "git-worktree.new-agent",
            json!({"slug":"u","command":["sleep","600"],"repo":repo}),
        )]),
    );
    assert!(out.status.success(), "{out:?}");
    let u = answers(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(tool_names(&u[&1]), names);
    assert_eq!(u[&4]["result"]["isError"], false, "{}", u[&4]);
    assert!(root.join("wt/u").is_dir());
}
