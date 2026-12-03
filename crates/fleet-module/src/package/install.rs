//! Installing packages (ADR 0182; modules spec §2): where they come from,
//! copying them into `~/.fleet/modules/<name>/`, the content hash that pins
//! them, and checking an installed folder against it before it is loaded.
//!
//! The installed record (source, commit, hash, approved capabilities,
//! enabled) lives in the node's store, not here: this module only touches
//! the filesystem and runs `git`. Nothing here scans a folder for
//! packages: a package is loaded by its record's name, from
//! [`modules_dir`] only (no repository-local modules).

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use super::{Code, Package};

/// The folder under the state dir (`~/.fleet`) that holds installed
/// packages, one folder per module named after it.
pub const MODULES_DIR: &str = "modules";

/// `<state_dir>/modules`: the only place packages are loaded from.
pub fn modules_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(MODULES_DIR)
}

/// Where `fleet module add` takes a package from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A folder outside any git repository, copied as it is.
    Path(PathBuf),
    /// A git URL (or a local bare repository), cloned at its default
    /// branch's head; the commit is pinned.
    Git(String),
}

impl Source {
    /// Classifies `s`: a URL (`scheme://…`, `host:path`) or a local bare
    /// repository is git; any other absolute path is a folder, refused when
    /// it is inside a git repository or worktree (spec §2: code an agent
    /// can edit must not become trusted code; its git URL pins a commit).
    pub fn parse(s: &str) -> Result<Source, String> {
        if s.is_empty() {
            return Err("no source: give a folder or a git URL".into());
        }
        if s.starts_with('-') {
            return Err(format!("{s:?} is not a folder or a git URL"));
        }
        // `<transport>::<address>` runs a remote helper (`ext::` a command).
        if remote_helper(s) {
            return Err(format!("{s:?}: git remote helpers (`::`) are not allowed"));
        }
        if s.contains("://") {
            return Ok(Source::Git(s.into()));
        }
        if s.starts_with('/') {
            let path = PathBuf::from(s);
            return match repo_kind(&path)? {
                RepoKind::Bare => Ok(Source::Git(s.into())),
                RepoKind::Inside => Err(format!(
                    "{s} is inside a git repository or worktree; install a module from a folder \
                     outside any repository, or from its git URL (file://{s} pins a commit)"
                )),
                RepoKind::None => Ok(Source::Path(path)),
            };
        }
        // scp-like `[user@]host:path`: a colon before any slash.
        if let Some((host, _)) = s.split_once(':')
            && !host.is_empty()
            && !host.contains('/')
        {
            return Ok(Source::Git(s.into()));
        }
        Err(format!(
            "{s:?}: a folder must be an absolute path (or give a git URL)"
        ))
    }
}

enum RepoKind {
    None,
    Bare,
    /// In a work tree, or inside a non-bare repository's git dir.
    Inside,
}

/// Whether `s` starts with git's `<transport>::` (a scheme-like word,
/// then `::`), which runs a remote helper. `ssh://[::1]/x` does not.
fn remote_helper(s: &str) -> bool {
    s.split_once("::").is_some_and(|(t, _)| {
        t.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    })
}

fn git() -> Command {
    let mut c = Command::new("git");
    c.env("GIT_TERMINAL_PROMPT", "0");
    // Nothing inherited may point git elsewhere, stop its discovery early
    // or inject config.
    for v in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_COMMON_DIR",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG",
    ] {
        c.env_remove(v);
    }
    c.stdin(std::process::Stdio::null());
    c
}

/// Whether `path` is a bare repository, inside a repository, or neither.
/// Fails closed: a `.git` entry in `path` or any ancestor is "inside"
/// whatever git says, and a git error other than "not a git repository"
/// refuses the source.
fn repo_kind(path: &Path) -> Result<RepoKind, String> {
    let dot_git = path
        .ancestors()
        .any(|a| std::fs::symlink_metadata(a.join(".git")).is_ok());
    let out = git()
        .arg("-C")
        .arg(path)
        .args([
            "rev-parse",
            "--is-bare-repository",
            "--is-inside-work-tree",
            "--is-inside-git-dir",
        ])
        .output();
    let kind = match out {
        // No git: only the `.git` walk can tell.
        Err(_) => RepoKind::None,
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let flags: Vec<bool> = text.lines().map(|l| l.trim() == "true").collect();
            match flags.as_slice() {
                [true, ..] => RepoKind::Bare,
                [false, false, false] => RepoKind::None,
                _ => RepoKind::Inside,
            }
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.contains("not a git repository") {
                return Err(format!(
                    "{}: cannot tell whether it is in a git repository: {}",
                    path.display(),
                    err.trim()
                ));
            }
            RepoKind::None
        }
    };
    Ok(match kind {
        RepoKind::None if dot_git => RepoKind::Inside,
        k => k,
    })
}

/// A package copied into a staging folder inside the modules folder,
/// checked and hashed, not installed yet. Dropping it deletes the folder;
/// [`install`] moves it into place.
#[derive(Debug)]
pub struct Staged {
    dir: PathBuf,
    pub package: Package,
    /// The content hash of the copy (see [`hash_dir`]).
    pub hash: String,
    /// For a git source, the commit it was cloned at.
    pub commit: Option<String>,
}

impl Staged {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The capabilities it declares, as the manifest writes them.
    pub fn capabilities(&self) -> Vec<String> {
        capabilities(&self.package)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The capabilities `package` declares (its core part's; the UI part is
/// M5.2's), as the manifest writes them.
pub fn capabilities(package: &Package) -> Vec<String> {
    package
        .core
        .manifest
        .capabilities()
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// Copies (or clones) `source` into a new staging folder in `modules_dir`,
/// then hashes and checks the copy: what is hashed and checked is what
/// [`install`] puts in place. `nodes` are as for [`super::load`].
pub fn stage(source: &Source, modules_dir: &Path, nodes: &[&str]) -> Result<Staged, String> {
    std::fs::create_dir_all(modules_dir).map_err(|e| format!("{}: {e}", modules_dir.display()))?;
    // Management requests run one at a time, so no other stage is live.
    sweep(modules_dir);
    let dir = scratch(modules_dir, "staging");
    // Owned from here, so an early return deletes it.
    let mut staged = Staged {
        dir,
        package: placeholder(),
        hash: String::new(),
        commit: None,
    };
    match source {
        Source::Path(from) => {
            let meta = std::fs::metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
            if !meta.is_dir() {
                return Err(format!("{} is not a folder", from.display()));
            }
            copy_tree(from, &staged.dir, Path::new(""))?;
        }
        Source::Git(url) => {
            let out = git()
                .args(["-c", "protocol.ext.allow=never", "clone", "--quiet"])
                .args(["--no-hardlinks", "--", url])
                .arg(&staged.dir)
                .output()
                .map_err(|e| format!("running git: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "git clone {url} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let out = git()
                .arg("-C")
                .arg(&staged.dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .map_err(|e| format!("running git: {e}"))?;
            if !out.status.success() {
                return Err(format!("{url} has no commit to install"));
            }
            staged.commit = Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
            let dot_git = staged.dir.join(".git");
            std::fs::remove_dir_all(&dot_git).map_err(|e| format!("{}: {e}", dot_git.display()))?;
        }
    }
    staged.hash = hash_dir(&staged.dir)?;
    staged.package = super::load(&staged.dir, nodes)?;
    // No package may take a built-in's name (ADR 0180 §6): its actions and
    // storage would mix with theirs.
    if crate::builtin::package(&staged.package.name).is_some() {
        return Err(format!(
            "{:?} is a built-in module's name; a package may not use it",
            staged.package.name
        ));
    }
    check_files(&staged.dir, &staged.package)?;
    Ok(staged)
}

/// Moves `staged` into `modules_dir/<name>`, replacing what is there.
pub fn install(mut staged: Staged, modules_dir: &Path) -> Result<PathBuf, String> {
    let target = modules_dir.join(&staged.package.name);
    let old = scratch(modules_dir, "old");
    let had_old = match std::fs::rename(&target, &old) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("{}: {e}", target.display())),
    };
    if let Err(e) = std::fs::rename(&staged.dir, &target) {
        if had_old {
            let _ = std::fs::rename(&old, &target);
        }
        return Err(format!("{}: {e}", target.display()));
    }
    // Installed: no longer the staging folder's to delete.
    staged.dir = PathBuf::new();
    if had_old {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(target)
}

/// Deletes `modules_dir/<name>`, if there.
pub fn remove(modules_dir: &Path, name: &str) -> Result<(), String> {
    let dir = modules_dir.join(name);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// Loads installed module `name` from `modules_dir/<name>` after checking
/// the folder still has content hash `hash` (an edit in place refuses the
/// load until `fleet module update`). `Err` names the module.
pub fn load_installed(
    modules_dir: &Path,
    name: &str,
    hash: &str,
    nodes: &[&str],
) -> Result<Package, String> {
    load_installed_code(modules_dir, name, hash, nodes).map(|i| i.package)
}

/// An installed package as checked against its hash, with its WASM
/// component when `[core]` names one.
#[derive(Clone, Debug)]
pub struct Installed {
    pub package: Package,
    /// The component's bytes, as hashed: never read again after the check,
    /// so what runs is what was approved (ADR 0189). `package` is parsed
    /// from `module.toml`'s hashed bytes too.
    pub wasm: Option<Vec<u8>>,
}

/// [`load_installed`], also keeping the bytes of the package's `[core]
/// wasm` component, read in the same pass that hashed them.
pub fn load_installed_code(
    modules_dir: &Path,
    name: &str,
    hash: &str,
    nodes: &[&str],
) -> Result<Installed, String> {
    let dir = modules_dir.join(name);
    // Which files to keep: `module.toml`, and the component the manifest
    // names now. The package is parsed from the kept, hashed bytes, which
    // must name the same component.
    let wasm_of = |p: &Package| match &p.core.code {
        Code::Wasm(path) => Some(normal(path)),
        _ => None,
    };
    let first = super::load(&dir, nodes).ok();
    let wasm_path = first.as_ref().and_then(wasm_of);
    let manifest_path = Path::new(super::MANIFEST_FILE);
    let mut keep = vec![manifest_path];
    keep.extend(wasm_path.as_deref());
    let mut kept: Vec<Option<Vec<u8>>> = vec![None; keep.len()];
    check_installed(modules_dir, name, hash, |rel, chunk| {
        if let Some(at) = keep.iter().position(|k| *k == rel) {
            kept[at]
                .get_or_insert_with(Vec::new)
                .extend_from_slice(chunk);
        }
    })?;
    let manifest_file = dir.join(super::MANIFEST_FILE);
    let text = kept[0]
        .take()
        .ok_or_else(|| format!("module {name}: {} is missing", manifest_file.display()))?;
    let package = String::from_utf8(text)
        .map_err(|e| e.to_string())
        .and_then(|text| super::parse(&text, nodes))
        .map_err(|e| format!("module {name}: {}: {e}", manifest_file.display()))?;
    let package = named(package, name)?;
    if wasm_of(&package) != wasm_path {
        return Err(format!(
            "module {name}: its module.toml changed while it was read"
        ));
    }
    let wasm =
        match wasm_path {
            None => None,
            Some(path) => Some(kept.pop().flatten().ok_or_else(|| {
                format!("module {name}: {} is not in the package", path.display())
            })?),
        };
    Ok(Installed { package, wasm })
}

/// `path` without its `.` parts, as [`walk`] spells a file's path.
fn normal(path: &str) -> PathBuf {
    Path::new(path)
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect()
}

/// Files of a package's folder, by path in it.
pub type Files = BTreeMap<PathBuf, Vec<u8>>;

/// [`load_installed`], also giving `module.toml` and the files in the role
/// files' folders (and below) as they were hashed (ADR 0186), so what is
/// used is what the user approved even if the folder changes right after.
/// Each file is cut after `cap + 1` bytes, so a reader can tell one over
/// `cap`; the package is parsed from these bytes too, so its `module.toml`
/// must be within `cap`.
pub fn read_installed(
    modules_dir: &Path,
    name: &str,
    hash: &str,
    nodes: &[&str],
    cap: usize,
) -> Result<(Package, Files), String> {
    let manifest = super::MANIFEST_FILE;
    // Read ahead only to pick what to keep: if it is not what gets hashed,
    // the hash refuses the module.
    let folders = role_folders(&modules_dir.join(name).join(manifest), nodes, cap);
    let mut files = Files::new();
    check_installed(modules_dir, name, hash, |rel, chunk| {
        if rel != Path::new(manifest) && !folders.iter().any(|f| rel.starts_with(f)) {
            return;
        }
        let kept = files.entry(rel.to_path_buf()).or_default();
        let room = (cap + 1).saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
    })?;
    let text = match files.get(Path::new(manifest)) {
        Some(b) if b.len() <= cap => std::str::from_utf8(b).map_err(|_| "is not UTF-8".to_owned()),
        Some(_) => Err(format!("is over {} KiB", cap / 1024)),
        None => Err("is missing".to_owned()),
    }
    .map_err(|e| format!("module {name}: {manifest} {e}"))?;
    let package =
        super::parse(text, nodes).map_err(|e| format!("module {name}: {manifest}: {e}"))?;
    Ok((named(package, name)?, files))
}

/// The folders (in the package) of the role files `manifest` names; none
/// if it cannot be read or parsed.
fn role_folders(manifest: &Path, nodes: &[&str], cap: usize) -> Vec<PathBuf> {
    let Ok((f, _)) = open_regular(manifest) else {
        return Vec::new();
    };
    let mut text = String::new();
    if f.take(cap as u64).read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    let Ok(package) = super::parse(&text, nodes) else {
        return Vec::new();
    };
    package
        .roles
        .iter()
        .filter_map(|r| normal(r).parent().map(Path::to_path_buf))
        .collect()
}

/// `modules_dir/<name>`, checked to be a real folder with content hash
/// `hash`; `each` sees every file's bytes as they are hashed.
fn check_installed(
    modules_dir: &Path,
    name: &str,
    hash: &str,
    each: impl FnMut(&Path, &[u8]),
) -> Result<PathBuf, String> {
    let dir = modules_dir.join(name);
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "module {name}: {} is not a folder (fleet module update {name} reinstalls it)",
            dir.display()
        ));
    }
    let now = hash_each(&dir, each).map_err(|e| format!("module {name}: {e}"))?;
    if now != hash {
        return Err(format!(
            "module {name}: its files changed since it was installed (fleet module update \
             {name} reinstalls it from its source)"
        ));
    }
    Ok(dir)
}

fn named(package: Package, name: &str) -> Result<Package, String> {
    if package.name != name {
        return Err(format!(
            "module {name}: its module.toml names {:?}",
            package.name
        ));
    }
    Ok(package)
}

/// What an update changes in the approved capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapDiff {
    /// Declared now, not approved before: approval is asked again.
    pub added: Vec<String>,
    /// Approved before, not declared now.
    pub removed: Vec<String>,
}

pub fn cap_diff(approved: &[String], declared: &[String]) -> CapDiff {
    CapDiff {
        added: declared
            .iter()
            .filter(|c| !approved.contains(c))
            .cloned()
            .collect(),
        removed: approved
            .iter()
            .filter(|c| !declared.contains(c))
            .cloned()
            .collect(),
    }
}

/// A package's content hash (ADR 0182 §3): `sha256:<hex>` over every
/// regular file under `dir`, in byte order of their `/`-separated relative
/// paths, each as `path NUL mode NUL length(u64 BE) bytes` where `mode` is
/// `x` when any execute bit is set, else `-`. Folders count only through
/// their files. A symlink or any other kind of file is an error, so a
/// package cannot point outside its folder.
pub fn hash_dir(dir: &Path) -> Result<String, String> {
    hash_each(dir, |_, _| {})
}

/// The relative paths of the regular files under `dir`, as [`hash_dir`]
/// spells them (byte for byte).
fn files_of(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    walk(dir, Path::new(""), &mut files)?;
    Ok(files
        .into_iter()
        .map(|(rel, _, _)| PathBuf::from(std::ffi::OsStr::from_bytes(&rel)))
        .collect())
}

/// [`hash_dir`], showing `each` every file's relative path and bytes, in
/// chunks as they are hashed (an empty file as one empty chunk).
fn hash_each(dir: &Path, mut each: impl FnMut(&Path, &[u8])) -> Result<String, String> {
    let mut files = Vec::new();
    walk(dir, Path::new(""), &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    for (rel, path, exec) in files {
        let (mut f, meta) = open_regular(&path)?;
        let len = meta.len();
        if (meta.permissions().mode() & 0o111 != 0) != exec {
            return Err(format!("{}: changed while it was read", path.display()));
        }
        h.update(&rel);
        h.update([0, if exec { b'x' } else { b'-' }, 0]);
        h.update(len.to_be_bytes());
        let name = Path::new(std::ffi::OsStr::from_bytes(&rel));
        each(name, &[]);
        let mut read = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            read += n as u64;
            h.update(&buf[..n]);
            each(name, &buf[..n]);
        }
        if read != len {
            return Err(format!("{}: changed while it was read", path.display()));
        }
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// Collects `(relative path bytes, path, executable)` of the regular files
/// under `root/rel`.
fn walk(root: &Path, rel: &Path, out: &mut Vec<(Vec<u8>, PathBuf, bool)>) -> Result<(), String> {
    let dir = root.join(rel);
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let rel = rel.join(entry.file_name());
        let path = root.join(&rel);
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ft = meta.file_type();
        if ft.is_dir() {
            walk(root, &rel, out)?;
        } else if ft.is_file() {
            let exec = meta.permissions().mode() & 0o111 != 0;
            out.push((rel.as_os_str().as_bytes().to_vec(), path, exec));
        } else if ft.is_symlink() {
            return Err(format!(
                "{}: a module package may not contain symlinks",
                rel.display()
            ));
        } else {
            return Err(format!(
                "{}: a module package holds only files and folders",
                rel.display()
            ));
        }
    }
    Ok(())
}

/// Copies the files and folders under `from/rel` to `to/rel`, refusing
/// symlinks and special files.
fn copy_tree(from: &Path, to: &Path, rel: &Path) -> Result<(), String> {
    let dst = to.join(rel);
    std::fs::create_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let src = from.join(rel);
    let entries = std::fs::read_dir(&src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", src.display()))?;
        if entry.file_name() == ".git" {
            return Err(format!(
                "{}: a module folder may not hold a git repository (add it by its git URL)",
                rel.join(".git").display()
            ));
        }
        let rel = rel.join(entry.file_name());
        let path = from.join(&rel);
        let ft = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .file_type();
        if ft.is_dir() {
            copy_tree(from, to, &rel)?;
        } else if ft.is_file() {
            copy_file(&path, &to.join(&rel))?;
        } else if ft.is_symlink() {
            return Err(format!(
                "{}: a module package may not contain symlinks",
                rel.display()
            ));
        } else {
            return Err(format!(
                "{}: a module package holds only files and folders",
                rel.display()
            ));
        }
    }
    Ok(())
}

/// Opens `path` as a regular file without following a symlink (or
/// blocking on a FIFO) swapped in after it was listed.
fn open_regular(path: &Path) -> Result<(std::fs::File, std::fs::Metadata), String> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    Ok((f, meta))
}

/// Copies regular file `from` to a new file `to`, from the descriptor it
/// checked, keeping its permission bits.
fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    let (mut src, meta) = open_regular(from)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(meta.permissions().mode() & 0o777)
        .open(to)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    std::io::copy(&mut src, &mut dst).map_err(|e| format!("{}: {e}", from.display()))?;
    Ok(())
}

/// Deletes the staging and old folders a crashed daemon left behind (a
/// stage or install that finished cleans up after itself).
fn sweep(modules_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(modules_dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".staging-") || name.starts_with(".old-") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The files the manifest names (`wasm`, a `command` path, `roles`) must
/// be regular files in the package (ADR 0181 §5 checked their text).
fn check_files(dir: &Path, package: &Package) -> Result<(), String> {
    let mut named: Vec<&str> = package.roles.iter().map(String::as_str).collect();
    match &package.core.code {
        Code::Wasm(p) => named.push(p),
        Code::Command(argv) if argv[0].contains('/') => named.push(&argv[0]),
        _ => {}
    }
    // Spelled exactly as the file is (a case-insensitive file system would
    // find `Core.wasm` as `core.wasm`, which the load then cannot).
    let files = files_of(dir)?;
    for rel in named {
        if !files.contains(&normal(rel)) {
            return Err(format!(
                "module.toml names {rel:?}, which is not a file in the package \
                 (names are matched exactly, case included)"
            ));
        }
    }
    Ok(())
}

/// A fresh, unused path `modules_dir/.<what>-<pid>-<n>`: dot-prefixed, so
/// never a module's name.
fn scratch(modules_dir: &Path, what: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = modules_dir.join(format!(".{what}-{}-{n}", std::process::id()));
        if std::fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
}

fn placeholder() -> Package {
    Package {
        name: String::new(),
        version: String::new(),
        description: String::new(),
        core: super::Core::default(),
        ui: None,
        roles: Vec::new(),
    }
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
