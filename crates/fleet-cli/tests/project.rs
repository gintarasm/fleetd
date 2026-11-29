//! `fleet project …`, `--project` filters and project stamping on user
//! spawns (ADR 0140), end to end against a real `fleetd` with a temp
//! state dir and home.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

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
const SLEEP: &[&str] = &["/bin/sh", "-c", "exec sleep 600"];

struct Daemon {
    child: Child,
    dir: TempDir,
    /// Canonical temp root: `home/` is the daemon's `HOME`.
    root: PathBuf,
}

impl Daemon {
    fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("roles")).unwrap();
        let child = Command::new(fleetd_bin())
            .env("FLEETD_LOGIN_ENV", "off")
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("--state-dir")
            .arg(&root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fleetd");
        let sock = root.join("fleetd.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(Instant::now() < deadline, "daemon not ready within 5s");
            std::thread::sleep(Duration::from_millis(5));
        }
        Daemon { child, dir, root }
    }

    fn fleet_in(&self, token: Option<&str>, cwd: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new(FLEET);
        cmd.env_remove("FLEET_AGENT_TOKEN")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        if let Some(t) = token {
            cmd.env("FLEET_AGENT_TOKEN", t);
        }
        cmd.current_dir(cwd)
            .arg("--state-dir")
            .arg(self.dir.path())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run fleet")
    }

    fn user(&self, args: &[&str]) -> Output {
        self.fleet_in(None, &self.root, args)
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.fleet_in(None, cwd, args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    /// A folder under the temp root, made.
    fn folder(&self, rel: &str) -> PathBuf {
        let p = self.root.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// `fleet spawn` in `cwd` with `extra` options; the new id.
    fn spawn(&self, cwd: &Path, extra: &[&str]) -> u64 {
        let mut args = vec!["spawn"];
        args.extend_from_slice(extra);
        args.extend_from_slice(SLEEP);
        self.ok(cwd, &args).trim().parse().unwrap()
    }

    fn agents(&self) -> Vec<serde_json::Value> {
        serde_json::from_str(&self.ok(&self.root, &["ls", "--json"])).unwrap()
    }

    fn labels_of(&self, id: u64) -> serde_json::Value {
        self.agents()
            .into_iter()
            .find(|a| a["id"].as_u64() == Some(id))
            .expect("listed")["labels"]
            .clone()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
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
    assert!(out.status.success(), "{}", text(&out.stderr));
}

fn ids(v: &[serde_json::Value]) -> Vec<u64> {
    let mut ids: Vec<u64> = v.iter().filter_map(|a| a["id"].as_u64()).collect();
    ids.sort_unstable();
    ids
}

/// An agent's token: a spawned shell writes it to a file.
fn agent_token(d: &Daemon, cwd: &Path) -> (u64, String) {
    let tok = d.root.join(format!("tok-{}", std::process::id()));
    let _ = std::fs::remove_file(&tok);
    let script = format!(
        "printf %s \"$FLEET_AGENT_TOKEN\" > {0}.tmp && mv {0}.tmp {0}; exec sleep 600",
        tok.display()
    );
    let id: u64 = d
        .ok(cwd, &["spawn", "/bin/sh", "-c", &script])
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(t) = std::fs::read_to_string(&tok) {
            return (id, t);
        }
        assert!(Instant::now() < deadline, "no token");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn project_new_ls_edit_rm() {
    let d = Daemon::start();
    let web = d.folder("dev/rent-web");
    d.folder("dev/rent-api");
    d.folder("home/notes");
    // `~` reaches the daemon unexpanded (quoted) and is the daemon's home;
    // a relative folder is made absolute against the shell's.
    let dev = d.root.join("dev");
    let out = d.ok(&dev, &["project", "new", "rent-web", "rent-web", "~/notes"]);
    assert!(out.contains("rent-web"), "{out}");
    let json: serde_json::Value =
        serde_json::from_str(&d.ok(&d.root, &["project", "ls", "--json"])).unwrap();
    let p = &json["projects"][0];
    assert_eq!(p["name"], "rent-web");
    assert_eq!(
        p["folders"],
        serde_json::json!([s(&web), s(&d.root.join("home/notes"))])
    );
    let table = d.ok(&d.root, &["project", "ls"]);
    assert!(table.starts_with("NAME"), "{table}");
    assert!(table.contains(&s(&web)), "{table}");

    // Edit: folders replaced, a default, then a rename.
    let api = s(&d.root.join("dev/rent-api"));
    d.ok(
        &d.root,
        &[
            "project",
            "edit",
            "rent-web",
            "--folder",
            &s(&web),
            "--folder",
            &api,
            "--default",
            &api,
        ],
    );
    d.ok(
        &d.root,
        &["project", "edit", "rent-web", "--rename", "rent"],
    );
    let json: serde_json::Value =
        serde_json::from_str(&d.ok(&d.root, &["project", "ls", "--json"])).unwrap();
    let p = &json["projects"][0];
    assert_eq!(p["name"], "rent");
    assert_eq!(p["folders"], serde_json::json!([s(&web), api]));
    assert_eq!(p["default_folder"], api);
    assert_eq!(p["aliases"], serde_json::json!(["rent-web"]));

    // Refusals: overlap (exit 2, names the project), an agent (exit 3).
    let out = d.user(&["project", "new", "inner", &s(&web.join("sub"))]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("\"rent\""),
        "{}",
        text(&out.stderr)
    );
    let (_, token) = agent_token(&d, &d.root);
    let out = d.fleet_in(Some(&token), &d.root, &["project", "rm", "rent"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    let out = d.fleet_in(Some(&token), &d.root, &["project", "ls", "--json"]);
    assert_eq!(out.status.code(), Some(0), "agents may list");

    d.ok(&d.root, &["project", "rm", "rent"]);
    let json: serde_json::Value =
        serde_json::from_str(&d.ok(&d.root, &["project", "ls", "--json"])).unwrap();
    assert_eq!(json["projects"], serde_json::json!([]));
    let out = d.user(&["project", "rm", "rent"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}

#[test]
fn ls_filters_by_project() {
    let d = Daemon::start();
    let p = d.folder("p");
    let elsewhere = d.folder("elsewhere");
    // Started before the project exists: no label, placed by its cwd.
    let by_cwd = d.spawn(&p, &[]);
    assert!(d.labels_of(by_cwd).get("project").is_none());
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    let labelled = d.spawn(&elsewhere, &["--label", "project=p"]);
    let outside = d.spawn(&elsewhere, &[]);

    let out = d.ok(&d.root, &["ls", "--project", "p", "--json"]);
    let got: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(ids(&got), vec![by_cwd, labelled]);
    let table = d.ok(&d.root, &["ls", "--project", "p"]);
    assert_eq!(table.lines().count(), 3, "{table}");
    assert!(!table.contains(&format!("\n{outside} ")), "{table}");

    let out = d.ok(&d.root, &["tree", "--project", "p", "--json"]);
    let roots: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(ids(&roots), vec![by_cwd, labelled]);

    // An unknown project is a usage error.
    let out = d.user(&["ls", "--project", "nope"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}

#[test]
fn spawn_stamps_project_from_cwd() {
    let d = Daemon::start();
    let p = d.folder("dev/fleetd");
    git(&p, &["init", "-q", "-b", "main"]);
    git(&p, &["commit", "-q", "--allow-empty", "-m", "init"]);
    d.ok(&d.root, &["project", "new", "fleetd", &s(&p)]);
    let sub = d.folder("dev/fleetd/crates");
    let a = d.spawn(&sub, &[]);
    assert_eq!(d.labels_of(a)["project"], "fleetd");
    let b = d.spawn(&d.root, &["--cwd", &s(&p)]);
    assert_eq!(d.labels_of(b)["project"], "fleetd");
    // A linked worktree outside the project's folders: by its main checkout.
    git(
        &p,
        &["worktree", "add", "-q", "../../wt/issue-1", "-b", "issue-1"],
    );
    let wt = d.root.join("wt/issue-1");
    let c = d.spawn(&wt, &[]);
    assert_eq!(d.labels_of(c)["project"], "fleetd");
    // Outside every project: no label.
    let e = d.spawn(&d.folder("other"), &[]);
    assert!(d.labels_of(e).get("project").is_none());
}

#[test]
fn spawn_keeps_explicit_project_label() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    let a = d.spawn(&p, &["--label", "project=mine"]);
    assert_eq!(d.labels_of(a)["project"], "mine");
}

#[test]
fn role_project_label_wins() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    std::fs::write(
        d.root.join("roles/tagged.toml"),
        "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\nlabels = { project = \"x\" }\n",
    )
    .unwrap();
    std::fs::write(
        d.root.join("roles/plain.toml"),
        "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n",
    )
    .unwrap();
    let tagged: u64 = d
        .ok(&p, &["spawn", "--role", "tagged"])
        .trim()
        .parse()
        .unwrap();
    assert_eq!(d.labels_of(tagged)["project"], "x");
    let plain: u64 = d
        .ok(&p, &["spawn", "--role", "plain"])
        .trim()
        .parse()
        .unwrap();
    assert_eq!(d.labels_of(plain)["project"], "p");
    let explicit: u64 = d
        .ok(&p, &["spawn", "--role", "plain", "--label", "project=y"])
        .trim()
        .parse()
        .unwrap();
    assert_eq!(d.labels_of(explicit)["project"], "y");
}

#[test]
fn agent_child_inherits_project_even_outside_folders() {
    let d = Daemon::start();
    let p = d.folder("p");
    let q = d.folder("q");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    d.ok(&d.root, &["project", "new", "q", &s(&q)]);
    let (parent, token) = agent_token(&d, &p);
    assert_eq!(d.labels_of(parent)["project"], "p");
    // The child works in another project's folder: allowed, still in p.
    let mut args = vec!["spawn", "--cwd"];
    let q_s = s(&q);
    args.push(&q_s);
    args.extend_from_slice(SLEEP);
    let out = d.fleet_in(Some(&token), &q, &args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let child: u64 = text(&out.stdout).trim().parse().unwrap();
    let labels = d.labels_of(child);
    assert_eq!(labels["project"], "p");
    assert_eq!(labels["fleet.parent"], parent.to_string());
}
