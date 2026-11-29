//! The git checkout an agent's cwd is in (ADR 0085): repository and
//! worktree names and the checked-out branch, read from the files under
//! `.git` (never by running `git`), on the node's host, and cached per cwd
//! for [`GIT_TTL`].
//!
//! A lookup walks up from the cwd to the first `.git`. A directory is a
//! main checkout; a file (`gitdir: <path>`) is a linked worktree or a
//! submodule, whose git directory names the shared one in `commondir`.
//! `HEAD` gives the branch (`ref: refs/heads/<branch>`) or, detached, the
//! commit. A main checkout is its own `main_checkout`; a linked worktree's
//! is the folder holding the shared `.git` (none when that is bare). Only
//! `stat`s and two or three small reads: no index, so no dirty marker.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fleet_proto::GitInfo;

/// How long a cwd's answer is reused: a branch switch shows within this
/// (plus the client's own list interval).
pub const GIT_TTL: Duration = Duration::from_secs(3);
/// Most directories walked up from a cwd.
const MAX_DEPTH: usize = 64;
/// Most bytes read from `HEAD`, `.git` or `commondir`.
const MAX_FILE: u64 = 4096;
/// Cached cwds kept before stale ones are dropped.
const MAX_ENTRIES: usize = 256;
/// Hex digits shown for a detached commit.
const SHORT_HASH: usize = 7;

/// The checkout holding `cwd`, or `None` when it is in none (or `cwd` is
/// not absolute, or its `.git` cannot be read).
pub fn read_git(cwd: &Path) -> Option<GitInfo> {
    if !cwd.is_absolute() {
        return None;
    }
    let (root, dot_git) = cwd
        .ancestors()
        .take(MAX_DEPTH)
        .map(|d| (d, d.join(".git")))
        .find(|(_, g)| fs::symlink_metadata(g).is_ok())?;
    let meta = fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else {
        let text = read_small(&dot_git)?;
        let target = text.trim().strip_prefix("gitdir:")?.trim();
        normalize(&root.join(target))
    };
    let common = read_small(&git_dir.join("commondir")).map(|c| normalize(&git_dir.join(c.trim())));
    let root_name = file_name(root)?;
    let (repo, worktree, main) = match &common {
        // A linked worktree: the repository is where the shared git
        // directory lives, its main checkout the folder holding it (none
        // for a bare repository).
        Some(common) => (
            repo_name(common).unwrap_or_else(|| root_name.clone()),
            root_name,
            main_checkout(common),
        ),
        None => (root_name, String::new(), real(&normalize(root))),
    };
    let (branch, detached) = parse_head(&read_small(&git_dir.join("HEAD"))?)?;
    Some(GitInfo {
        repo,
        worktree,
        branch,
        detached,
        main_checkout: main.to_string_lossy().into_owned(),
    })
}

/// `HEAD`'s branch (`false`), or its commit's short hash (`true`).
fn parse_head(text: &str) -> Option<(String, bool)> {
    let text = text.trim();
    if let Some(r) = text.strip_prefix("ref:") {
        let r = r.trim();
        let branch = r
            .strip_prefix("refs/heads/")
            .or_else(|| r.strip_prefix("refs/"))
            .unwrap_or(r);
        return (!branch.is_empty()).then(|| (branch.to_owned(), false));
    }
    let hex = text.len() >= SHORT_HASH && text.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| (text[..SHORT_HASH].to_owned(), true))
}

/// The repository's name from its git directory: the folder holding
/// `.git`, or a bare `name.git` without its suffix.
fn repo_name(common: &Path) -> Option<String> {
    let name = file_name(common)?;
    if name == ".git" {
        return common.parent().and_then(file_name);
    }
    Some(name.strip_suffix(".git").unwrap_or(&name).to_owned())
}

/// The main checkout of a shared git directory: the folder holding
/// `.git`; empty for a bare repository (`name.git`).
///
/// As git finds a repository's main worktree: the shared git directory's
/// `core.worktree` when set (a submodule's, under the superproject's
/// `.git/modules/`), else the folder holding it when it is named `.git`,
/// else none (a bare repository, or one made with `--separate-git-dir`,
/// whose main checkout only its own `.git` file names). A real path
/// (symlinks resolved), so clients can compare it with project folders.
fn main_checkout(common: &Path) -> PathBuf {
    if let Some(wt) = read_small(&common.join("config")).and_then(|c| core_worktree(&c)) {
        return real(&normalize(&common.join(wt)));
    }
    match (file_name(common).as_deref(), common.parent()) {
        (Some(".git"), Some(top)) => real(top),
        _ => PathBuf::new(),
    }
}

/// `p` with symlinks resolved, when it exists.
fn real(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `[core] worktree = <path>` of a git config file's text.
fn core_worktree(config: &str) -> Option<String> {
    let mut in_core = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            let section = line.trim_matches(|c| c == '[' || c == ']').trim();
            in_core = section.eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("worktree")
        {
            let v = v.trim().trim_matches('"');
            return (!v.is_empty()).then(|| v.to_owned());
        }
    }
    None
}

fn file_name(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// `p` with `.` and `..` resolved by name (as git writes `commondir`).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

fn read_small(path: &Path) -> Option<String> {
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_FILE)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// [`read_git`] answers per cwd, each reused for [`GIT_TTL`].
#[derive(Default)]
pub struct GitCache {
    entries: Mutex<HashMap<String, (Instant, Option<GitInfo>)>>,
}

impl GitCache {
    /// The checkout holding `cwd`, read again once the cached answer is
    /// older than [`GIT_TTL`]. The files are read without the cache's lock.
    pub fn get(&self, cwd: &str) -> Option<GitInfo> {
        self.get_at(cwd, Instant::now())
    }

    fn get_at(&self, cwd: &str, now: Instant) -> Option<GitInfo> {
        if cwd.is_empty() {
            return None;
        }
        if let Some((at, info)) = self.lock().get(cwd)
            && now.saturating_duration_since(*at) < GIT_TTL
        {
            return info.clone();
        }
        let info = read_git(Path::new(cwd));
        let mut entries = self.lock();
        if entries.len() >= MAX_ENTRIES {
            entries.retain(|_, (at, _)| now.saturating_duration_since(*at) < GIT_TTL);
        }
        entries.insert(cwd.to_owned(), (now, info.clone()));
        info
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, Option<GitInfo>)>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn info(repo: &str, worktree: &str, branch: &str, detached: bool) -> GitInfo {
        GitInfo {
            repo: repo.into(),
            worktree: worktree.into(),
            branch: branch.into(),
            detached,
            main_checkout: String::new(),
        }
    }

    /// `read_git` without `main_checkout` (tested on its own).
    fn read(cwd: &Path) -> Option<GitInfo> {
        read_git(cwd).map(|g| GitInfo {
            main_checkout: String::new(),
            ..g
        })
    }

    fn main_of(cwd: &Path) -> Option<String> {
        read_git(cwd).map(|g| g.main_checkout)
    }

    #[test]
    fn git_info_main_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        // A main checkout, from its top folder and a subdirectory.
        let repo = base.join("fleetd");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        let sub = repo.join("crates/x");
        fs::create_dir_all(&sub).unwrap();
        let top = repo.to_string_lossy().into_owned();
        assert_eq!(main_of(&repo).as_deref(), Some(top.as_str()));
        assert_eq!(main_of(&sub).as_deref(), Some(top.as_str()));
        // A linked worktree elsewhere: its repository's main checkout.
        let admin = repo.join(".git/worktrees/issue-97");
        write(&admin.join("HEAD"), "ref: refs/heads/feat/x\n");
        write(&admin.join("commondir"), "../..\n");
        let wt = base.join("fleetd-wt/issue-97");
        write(&wt.join(".git"), &format!("gitdir: {}\n", admin.display()));
        fs::create_dir_all(wt.join("src")).unwrap();
        assert_eq!(main_of(&wt.join("src")).as_deref(), Some(top.as_str()));
        // A worktree of a bare repository has no main checkout.
        let bare = base.join("app.git");
        let admin = bare.join("worktrees/topic");
        write(&admin.join("HEAD"), "ref: refs/heads/t");
        write(&admin.join("commondir"), "../..");
        let topic = base.join("topic");
        write(&topic.join(".git"), "gitdir: ../app.git/worktrees/topic");
        assert_eq!(main_of(&topic).as_deref(), Some(""));
        // Outside a repository: no GitInfo at all.
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap();
        if read_git(&base).is_none() {
            assert_eq!(main_of(&plain), None);
        }
    }

    #[test]
    fn core_worktree_is_read_from_the_core_section() {
        assert_eq!(
            core_worktree("[core]\n\tbare = false\n\tworktree = ../../../lib\n"),
            Some("../../../lib".into())
        );
        assert_eq!(
            core_worktree("[remote \"o\"]\n\tworktree = x\n[core]\n\tbare = false\n"),
            None
        );
        assert_eq!(
            core_worktree("[Core]\nWorkTree = \"/a b\"\n"),
            Some("/a b".into())
        );
    }

    #[test]
    fn main_checkout_is_a_real_path() {
        let dir = tempfile::tempdir().unwrap();
        // Through a symlink, not canonicalised by the test.
        let real_dir = dir.path().join("real");
        let repo = real_dir.join("r");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real_dir, &link).unwrap();
        let want = fs::canonicalize(&repo).unwrap();
        assert_eq!(
            main_of(&link.join("r")),
            Some(want.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn git_info_main_checkout_of_a_real_worktree() {
        let run = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            assert!(ok, "git {args:?}");
        };
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let repo = base.join("r");
        fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        run(&repo, &["worktree", "add", "-q", "../r-wt", "-b", "wt"]);
        let top = repo.to_string_lossy().into_owned();
        assert_eq!(main_of(&repo).as_deref(), Some(top.as_str()));
        assert_eq!(main_of(&base.join("r-wt")).as_deref(), Some(top.as_str()));
        assert_eq!(read_git(&base.join("r-wt")).unwrap().worktree, "r-wt");

        // A submodule, and a linked worktree of it: the submodule's checkout.
        let outer = base.join("outer");
        fs::create_dir_all(&outer).unwrap();
        run(&outer, &["init", "-q", "-b", "main"]);
        run(
            &outer,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                repo.to_str().unwrap(),
                "lib",
            ],
        );
        let lib = outer.join("lib");
        let lib_s = lib.to_string_lossy().into_owned();
        assert_eq!(main_of(&lib).as_deref(), Some(lib_s.as_str()));
        run(&lib, &["worktree", "add", "-q", "../../lib-wt", "-b", "lw"]);
        assert_eq!(
            main_of(&base.join("lib-wt")).as_deref(),
            Some(lib_s.as_str())
        );

        // `--separate-git-dir`: the main checkout is itself; its linked
        // worktrees have none (git cannot find it from them either).
        let sep = base.join("sep");
        run(
            &base,
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                "sep.git",
                "sep",
            ],
        );
        let sep_s = sep.to_string_lossy().into_owned();
        assert_eq!(main_of(&sep).as_deref(), Some(sep_s.as_str()));
        run(
            &sep,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        run(&sep, &["worktree", "add", "-q", "../sep-wt", "-b", "s"]);
        assert_eq!(main_of(&base.join("sep-wt")).as_deref(), Some(""));
    }

    #[test]
    fn head_names_the_branch_or_the_detached_commit() {
        assert_eq!(
            parse_head("ref: refs/heads/fix/freeze-timeout\n"),
            Some(("fix/freeze-timeout".into(), false))
        );
        assert_eq!(
            parse_head("ref: refs/remotes/origin/main"),
            Some(("remotes/origin/main".into(), false))
        );
        assert_eq!(
            parse_head("1a4a202c0ffee00000000000000000000000000\n"),
            Some(("1a4a202".into(), true))
        );
        assert_eq!(parse_head(""), None);
        assert_eq!(parse_head("ref: "), None);
        assert_eq!(parse_head("not a hash"), None);
    }

    #[test]
    fn a_main_checkout_is_found_from_a_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("fleetd");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        let sub = repo.join("crates/fleet-node");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(read(&sub), Some(info("fleetd", "", "main", false)));
        assert_eq!(read(&repo), Some(info("fleetd", "", "main", false)));
    }

    #[test]
    fn a_linked_worktree_names_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("fleetd");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        let admin = repo.join(".git/worktrees/issue-97");
        write(&admin.join("HEAD"), "ref: refs/heads/feat/gui-git-branch\n");
        write(&admin.join("commondir"), "../..\n");
        let wt = dir.path().join("fleetd-wt/issue-97");
        write(&wt.join(".git"), &format!("gitdir: {}\n", admin.display()));
        assert_eq!(
            read(&wt),
            Some(info("fleetd", "issue-97", "feat/gui-git-branch", false))
        );
    }

    #[test]
    fn a_relative_gitdir_and_a_bare_common_dir() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("app.git");
        let admin = bare.join("worktrees/topic");
        write(
            &admin.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567",
        );
        write(&admin.join("commondir"), "../..");
        let wt = dir.path().join("topic");
        write(&wt.join(".git"), "gitdir: ../app.git/worktrees/topic");
        assert_eq!(read(&wt), Some(info("app", "topic", "0123456", true)));
    }

    #[test]
    fn a_submodule_is_its_own_repository() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("outer/.git/modules/lib");
        write(&modules.join("HEAD"), "ref: refs/heads/dev");
        let sub = dir.path().join("outer/lib");
        write(&sub.join(".git"), "gitdir: ../.git/modules/lib");
        assert_eq!(read(&sub), Some(info("lib", "", "dev", false)));
        // Its own main checkout (it has no shared git directory).
        let real = fs::canonicalize(&sub).unwrap();
        assert_eq!(main_of(&sub), Some(real.to_string_lossy().into_owned()));
    }

    #[test]
    fn outside_a_checkout_or_unreadable_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        // Unless the temp dir itself sits in a checkout.
        if read_git(dir.path()).is_none() {
            let plain = dir.path().join("plain");
            fs::create_dir_all(&plain).unwrap();
            assert_eq!(read_git(&plain), None);
        }
        assert_eq!(read_git(Path::new("relative/dir")), None);
        let broken = dir.path().join("broken");
        write(&broken.join(".git"), "not a gitdir line");
        assert_eq!(read_git(&broken), None);
    }

    #[test]
    fn the_cache_reuses_an_answer_until_it_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("r");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/one");
        let cwd = repo.to_str().unwrap();
        let cache = GitCache::default();
        let t0 = Instant::now();
        assert_eq!(cache.get_at(cwd, t0).unwrap().branch, "one");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/two");
        assert_eq!(cache.get_at(cwd, t0 + GIT_TTL / 2).unwrap().branch, "one");
        assert_eq!(cache.get_at(cwd, t0 + GIT_TTL).unwrap().branch, "two");
        assert_eq!(cache.get_at("", t0), None);
    }
}
