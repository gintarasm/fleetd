//! `fleet role list|show` end to end against a real `fleetd` with a temp
//! state dir and a temp repo (ADR 0131, 0132).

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
        // No built-ins: the listing does not depend on this machine's PATH.
        std::fs::write(
            dir.path().join("config.toml"),
            "[[gui.presets]]\nname = \"Claude (continue)\"\ncommand = [\"claude\", \"--continue\"]\n",
        )
        .unwrap();
        let roles = dir.path().join("roles");
        std::fs::create_dir(&roles).unwrap();
        std::fs::write(
            roles.join("overseer.toml"),
            "description = \"Oversees\"\nprogram = [\"claude\"]\ninstructions = \"overseer.md\"\n\
             spawnable_by = [\"user\"]\nmanages = \"fleet\"\n",
        )
        .unwrap();
        std::fs::write(roles.join("overseer.md"), "Brief workers; never merge.\n").unwrap();
        std::fs::write(
            roles.join("broken.toml"),
            "program = [\"x\"]\nsupervise = 1\n",
        )
        .unwrap();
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

    fn fleet(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(FLEET)
            .env_remove("FLEET_AGENT_TOKEN")
            .current_dir(cwd)
            .arg("--state-dir")
            .arg(self.dir.path())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run fleet")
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

fn repo() -> TempDir {
    let repo = TempDir::new().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    std::fs::create_dir_all(repo.path().join(".fleet/roles")).unwrap();
    std::fs::create_dir_all(repo.path().join("crates/x")).unwrap();
    std::fs::write(
        repo.path().join(".fleet/roles/coder.toml"),
        "description = \"Codes\"\nprogram = [\"claude\"]\nvars = [\"issue\"]\n\
         instructions_text = \"Fix #{issue}; keep fmt!(\\\"{}\\\") as is.\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.path().join(".fleet/roles/overseer.toml"),
        "program = [\"sh\"]\n",
    )
    .unwrap();
    repo
}

#[test]
fn role_list_shows_every_source_and_load_errors() {
    let d = Daemon::start();
    let repo = repo();
    let out = d.fleet(&repo.path().join("crates/x"), &["role", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines[0].starts_with("NAME"), "{stdout}");
    let row = |name: &str, source: &str| {
        lines
            .iter()
            .find(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                w.first() == Some(&name) && w.get(1) == Some(&source)
            })
            .unwrap_or_else(|| panic!("no {name} {source} in\n{stdout}"))
            .to_string()
    };
    assert!(row("broken", "user").contains("error: unknown key \"supervise\""));
    assert!(row("overseer", "user").ends_with("Oversees"));
    assert!(row("coder", "project").contains(" issue "));
    assert!(row("overseer", "project").contains("(shadowed by user)"));
    assert!(row("claude-continue", "preset").contains("claude --continue"));
    assert!(stdout.contains("/.fleet/roles\n"), "{stdout}");

    // --cwd outside any checkout: no project roles.
    let out = d.fleet(repo.path(), &["role", "list", "--cwd", "/"]);
    let stdout = text(&out.stdout);
    assert!(
        !stdout
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some("project")),
        "{stdout}"
    );
    assert!(stdout.contains("project roles: none"), "{stdout}");
}

#[test]
fn role_list_json_round_trips() {
    let d = Daemon::start();
    let repo = repo();
    let out = d.fleet(repo.path(), &["role", "list", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let roles = v["roles"].as_array().unwrap();
    let names: Vec<(String, String)> = roles
        .iter()
        .map(|r| {
            (
                r["spec"]["name"].as_str().unwrap().to_owned(),
                r["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            ("broken".to_owned(), "user".to_owned()),
            ("overseer".to_owned(), "user".to_owned()),
            ("coder".to_owned(), "project".to_owned()),
            ("overseer".to_owned(), "project".to_owned()),
            ("claude-continue".to_owned(), "preset".to_owned()),
        ]
    );
    assert_eq!(roles[1]["spec"]["manages"], "fleet");
    assert_eq!(roles[1]["spec"]["spawnable_by"][0], "user");
    assert_eq!(roles[3]["shadowed_by"], "user");
    assert_eq!(roles[4]["spec"]["title"], "Claude (continue)");
    assert_eq!(v["presets_in_use"], true);
    assert!(
        v["checkout"]
            .as_str()
            .unwrap()
            .ends_with(repo.path().file_name().unwrap().to_str().unwrap())
    );
}

#[test]
fn role_show_prints_the_definition_and_unknown_is_exit_1() {
    let d = Daemon::start();
    let repo = repo();
    let out = d.fleet(repo.path(), &["role", "show", "overseer"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("source:       user ("), "{stdout}");
    assert!(stdout.contains("manages:      fleet\n"), "{stdout}");
    assert!(
        stdout.ends_with("instructions (overseer.md):\nBrief workers; never merge.\n"),
        "{stdout}"
    );

    let out = d.fleet(repo.path(), &["role", "show", "coder", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Unsubstituted.
    assert_eq!(v["instructions"], "Fix #{issue}; keep fmt!(\"{}\") as is.");
    assert_eq!(v["role"]["source"], "project");

    let out = d.fleet(repo.path(), &["role", "show", "broken"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text(&out.stdout).contains("error:        unknown key \"supervise\" (cannot be spawned)")
    );

    let out = d.fleet(Path::new("/"), &["role", "show", "coder"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "fleet: unknown role \"coder\" (fleet role list shows the roles)\n"
    );
}
