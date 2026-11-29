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
        // Worktrees of `fleet wt new` under `<root>/wts`.
        std::fs::write(
            root.join("config.toml"),
            format!(
                "[workflows.git-worktree]\nroot = \"{}/wts\"\nfetch_base = false\n",
                root.display()
            ),
        )
        .unwrap();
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
    token_of(d, cwd, &[])
}

/// [`agent_token`] of an agent spawned with `extra` options.
fn token_of(d: &Daemon, cwd: &Path, extra: &[&str]) -> (u64, String) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tok = d.root.join(format!("tok-{n}"));
    let script = format!(
        "printf %s \"$FLEET_AGENT_TOKEN\" > {0}.tmp && mv {0}.tmp {0}; exec sleep 600",
        tok.display()
    );
    let mut args = vec!["spawn"];
    args.extend_from_slice(extra);
    args.extend_from_slice(&["/bin/sh", "-c", &script]);
    let id: u64 = d.ok(cwd, &args).trim().parse().unwrap();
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

fn spawn_out(d: &Daemon, token: Option<&str>, cwd: &Path, extra: &[&str]) -> u64 {
    let mut args = vec!["spawn"];
    args.extend_from_slice(extra);
    args.extend_from_slice(SLEEP);
    let out = d.fleet_in(token, cwd, &args);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    text(&out.stdout).trim().parse().unwrap()
}

#[test]
fn relative_cwd_with_dot_dot_is_resolved_before_stamping() {
    let d = Daemon::start();
    let rent = d.folder("dev/rent");
    let fleetd = d.folder("dev/fleetd");
    d.ok(&d.root, &["project", "new", "rent", &s(&rent)]);
    d.ok(&d.root, &["project", "new", "fleetd", &s(&fleetd)]);
    let a = d.spawn(&rent, &["--cwd", "../fleetd"]);
    assert_eq!(d.labels_of(a)["project"], "fleetd");
    let agent = d
        .agents()
        .into_iter()
        .find(|x| x["id"].as_u64() == Some(a))
        .unwrap();
    assert_eq!(agent["cwd"], s(&fleetd), "sent normalised");
}

#[test]
fn a_root_shell_spawns_as_the_user() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    // A terminal the user opened (`kind=shell`, no parent), outside p.
    let (shell, token) = token_of(&d, &d.folder("o"), &["--label", "kind=shell"]);
    assert!(d.labels_of(shell).get("project").is_none());
    let child = spawn_out(&d, Some(&token), &p, &[]);
    let labels = d.labels_of(child);
    assert_eq!(labels["project"], "p", "{labels}");
    assert!(labels.get("fleet.parent").is_none(), "{labels}");
}

#[test]
fn a_stale_token_spawns_as_the_user() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    let child = spawn_out(&d, Some("not-a-token-of-this-daemon"), &p, &[]);
    assert_eq!(d.labels_of(child)["project"], "p");
}

#[test]
fn symlinked_project_folders_match_physical_cwds() {
    let d = Daemon::start();
    // `dir.path()` is not canonical on macOS (/var -> /private/var); add a
    // symlink of our own for every platform.
    let real = d.folder("real/proj");
    let link = d.dir.path().join("link");
    std::os::unix::fs::symlink(d.dir.path().join("real"), &link).unwrap();
    let via_link = link.join("proj");
    d.ok(&d.root, &["project", "new", "p", &s(&via_link)]);
    let json: serde_json::Value =
        serde_json::from_str(&d.ok(&d.root, &["project", "ls", "--json"])).unwrap();
    assert_eq!(json["projects"][0]["folders"][0], s(&real), "stored real");
    // The same folder by its other name is an overlap.
    let out = d.user(&["project", "new", "q", &s(&real.join("sub"))]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    // Spawned in the physical folder, or by the link.
    let a = d.spawn(&real, &[]);
    assert_eq!(d.labels_of(a)["project"], "p");
    let b = d.spawn(&d.root, &["--cwd", &s(&via_link)]);
    assert_eq!(d.labels_of(b)["project"], "p");
}

#[test]
fn a_role_with_its_own_cwd_is_stamped_where_it_starts() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.folder("home/q");
    let q = d.root.join("home/q");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    d.ok(&d.root, &["project", "new", "q", "~/q"]);
    std::fs::write(
        d.root.join("roles/inp.toml"),
        format!(
            "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\ncwd = \"{}\"\n",
            p.display()
        ),
    )
    .unwrap();
    // `~` in the role's cwd is the daemon's home.
    std::fs::write(
        d.root.join("roles/inq.toml"),
        "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\ncwd = \"~/q\"\n",
    )
    .unwrap();
    let elsewhere = d.folder("elsewhere");
    let a: u64 = d
        .ok(&elsewhere, &["spawn", "--role", "inp"])
        .trim()
        .parse()
        .unwrap();
    assert_eq!(d.labels_of(a)["project"], "p");
    let b: u64 = d
        .ok(&elsewhere, &["spawn", "--role", "inq"])
        .trim()
        .parse()
        .unwrap();
    let agent = d
        .agents()
        .into_iter()
        .find(|x| x["id"].as_u64() == Some(b))
        .unwrap();
    assert_eq!(agent["cwd"], s(&q));
    assert_eq!(d.labels_of(b)["project"], "q");
}

#[test]
fn a_project_roles_label_wins_with_a_cwd() {
    let d = Daemon::start();
    let p = d.folder("p");
    git(&p, &["init", "-q", "-b", "main"]);
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    // A project role in p's checkout, spawned from outside it with --cwd.
    std::fs::create_dir_all(p.join(".fleet/roles")).unwrap();
    std::fs::write(
        p.join(".fleet/roles/tagged.toml"),
        "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\nlabels = { project = \"x\" }\n",
    )
    .unwrap();
    let out = d.ok(
        &d.folder("o"),
        &["spawn", "--role", "tagged", "--cwd", &s(&p)],
    );
    let id: u64 = out.trim().parse().unwrap();
    assert_eq!(d.labels_of(id)["project"], "x");
}

#[test]
fn wt_new_stamps_the_repos_project() {
    let d = Daemon::start();
    let p = d.folder("dev/repo");
    git(&p, &["init", "-q", "-b", "main"]);
    git(&p, &["commit", "-q", "--allow-empty", "-m", "init"]);
    d.ok(&d.root, &["project", "new", "repo", &s(&p)]);
    let out = d.ok(
        &p,
        &[
            "wt",
            "new",
            "issue-1",
            "--",
            "/bin/sh",
            "-c",
            "exec sleep 600",
        ],
    );
    let id: u64 = out.trim().parse().unwrap();
    let labels = d.labels_of(id);
    assert_eq!(labels["project"], "repo", "{labels}");
    assert!(
        labels["git.worktree"].as_str().unwrap().contains("/wts/"),
        "{labels}"
    );
}

#[test]
fn action_run_json_prints_the_ls_document_raw() {
    let d = Daemon::start();
    let p = d.folder("p");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    let out = d.ok(&d.root, &["action", "run", "projects.ls", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["projects"][0]["name"], "p", "not wrapped: {out}");
    let pretty = d.ok(&d.root, &["action", "run", "projects.ls"]);
    let v: serde_json::Value = serde_json::from_str(&pretty).unwrap();
    assert_eq!(v["projects"][0]["folders"][0], s(&p));
}

#[test]
fn edit_dropping_the_default_folder_needs_a_new_one() {
    let d = Daemon::start();
    let a = d.folder("a");
    let b = d.folder("b");
    d.ok(
        &d.root,
        &["project", "new", "p", &s(&a), &s(&b), "--default", &s(&b)],
    );
    let out = d.user(&["project", "edit", "p", "--folder", &s(&a)]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("default_folder"),
        "{}",
        text(&out.stderr)
    );
    d.ok(
        &d.root,
        &["project", "edit", "p", "--folder", &s(&a), "--default", ""],
    );
}

#[test]
fn tree_filters_by_project() {
    let d = Daemon::start();
    let p = d.folder("p");
    let o = d.folder("o");
    d.ok(&d.root, &["project", "new", "p", &s(&p)]);
    let (parent, token) = agent_token(&d, &p);
    let child = spawn_out(&d, Some(&token), &o, &[]);
    let other = d.spawn(&o, &[]);
    let out = d.ok(&d.root, &["tree", "--project", "p", "--json"]);
    let roots: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(ids(&roots), vec![parent]);
    assert_eq!(roots[0]["children"][0]["id"].as_u64(), Some(child));
    let text_out = d.ok(&d.root, &["tree", "--project", "p"]);
    assert!(!text_out.contains(&format!("#{other}")), "{text_out}");
    let out = d.user(&["tree", "--project", "nope"]);
    assert_ne!(out.status.code(), Some(0));
}
