//! `fleet module` end to end against a real `fleetd` with a temp state dir
//! (ADR 0182): approval, listing, exit codes, and agents refused.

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

struct Daemon {
    child: Child,
    dir: TempDir,
}

impl Daemon {
    fn start() -> Self {
        let dir = TempDir::new().unwrap();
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

    fn fleet_as(&self, token: Option<&str>, cwd: &Path, args: &[&str]) -> Output {
        let mut c = Command::new(FLEET);
        c.env_remove("FLEET_AGENT_TOKEN");
        if let Some(t) = token {
            c.env("FLEET_AGENT_TOKEN", t);
        }
        c.current_dir(cwd)
            .arg("--state-dir")
            .arg(self.dir.path())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run fleet")
    }

    fn fleet(&self, cwd: &Path, args: &[&str]) -> Output {
        self.fleet_as(None, cwd, args)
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

fn package(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("module.toml"),
        "schema = 1\nname = \"k8s\"\nversion = \"0.1.0\"\napi = \"fleet:module@1\"\n\
         description = \"Pods\"\n[core]\ncapabilities = [\"exec:kubectl\"]\n",
    )
    .unwrap();
}

#[test]
fn the_user_adds_lists_checks_and_removes_a_module() {
    let d = Daemon::start();
    let src = TempDir::new().unwrap();
    package(&src.path().join("k8s"));
    // A relative folder, from its parent; no terminal and no --yes: shown,
    // not installed.
    let out = d.fleet(src.path(), &["module", "add", "k8s"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("module   k8s 0.1.0\n"), "{shown}");
    assert!(shown.contains("capabilities:\n  exec:kubectl\n"), "{shown}");
    assert!(
        text(&out.stderr).contains("pass --yes"),
        "{}",
        text(&out.stderr)
    );
    // Only the built-ins are listed (ADR 0180 §6).
    let out = d.fleet(src.path(), &["module", "ls"]);
    let ls = text(&out.stdout);
    assert!(ls.contains("enabled  built-in"), "{ls}");
    assert!(!ls.contains("k8s"), "{ls}");

    let out = d.fleet(src.path(), &["module", "add", "--yes", "k8s"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).ends_with("installed k8s 0.1.0\n"));
    let out = d.fleet(Path::new("/"), &["module", "ls", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let k8s = &v
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "k8s")
        .unwrap();
    assert_eq!(k8s["enabled"], true);
    assert_eq!(k8s["builtin"], false);
    assert_eq!(k8s["capabilities"], serde_json::json!(["exec:kubectl"]));

    let out = d.fleet(Path::new("/"), &["module", "disable", "k8s"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = d.fleet(Path::new("/"), &["module", "ls"]);
    // Columns are as wide as the built-ins' names make them.
    let k8s_row = text(&out.stdout)
        .lines()
        .find(|l| l.starts_with("k8s "))
        .map(|l| l.split_whitespace().take(3).collect::<Vec<_>>().join(" "));
    assert!(
        k8s_row.as_deref() == Some("k8s 0.1.0 disabled"),
        "{}",
        text(&out.stdout)
    );
    let out = d.fleet(Path::new("/"), &["module", "enable", "k8s"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // Reload: fine, then the folder edited in place is a problem (exit 1).
    let out = d.fleet(Path::new("/"), &["module", "reload"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    std::fs::write(d.dir.path().join("modules/k8s/extra"), "x").unwrap();
    let out = d.fleet(Path::new("/"), &["module", "reload", "k8s"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stdout).contains("module k8s: its files changed"),
        "{}",
        text(&out.stdout)
    );
    let out = d.fleet(Path::new("/"), &["module", "update", "k8s"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = d.fleet(Path::new("/"), &["module", "reload"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));

    let out = d.fleet(Path::new("/"), &["module", "rm", "k8s"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = d.fleet(Path::new("/"), &["module", "rm", "k8s"]);
    assert_eq!(out.status.code(), Some(1), "unknown: {}", text(&out.stderr));
}

#[test]
fn an_agent_is_refused_with_exit_3() {
    let d = Daemon::start();
    let tok = d.dir.path().join("a.tok");
    let script = format!(
        "printf %s \"$FLEET_AGENT_TOKEN\" > {0}.tmp && mv {0}.tmp {0}; exec sleep 600",
        tok.display()
    );
    let out = d.fleet(Path::new("/"), &["spawn", "--", "/bin/sh", "-c", &script]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let deadline = Instant::now() + Duration::from_secs(30);
    let token = loop {
        if let Ok(s) = std::fs::read_to_string(&tok) {
            break s;
        }
        assert!(Instant::now() < deadline, "token never appeared");
        std::thread::sleep(Duration::from_millis(20));
    };
    let src = TempDir::new().unwrap();
    package(&src.path().join("k8s"));
    let k8s = src.path().join("k8s");
    for args in [
        vec!["module", "ls"],
        vec!["module", "add", "--yes", k8s.to_str().unwrap()],
        vec!["module", "reload"],
    ] {
        let out = d.fleet_as(Some(&token), Path::new("/"), &args);
        assert_eq!(
            out.status.code(),
            Some(3),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert!(
            text(&out.stderr).contains("only the user manages modules"),
            "{}",
            text(&out.stderr)
        );
    }
    assert!(!d.dir.path().join("modules/k8s").exists());
}
