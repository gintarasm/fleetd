use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use super::*;
use crate::package::LOCAL_NODE;

const NODES: &[&str] = &[LOCAL_NODE];

fn manifest(name: &str, caps: &[&str]) -> String {
    let caps = caps
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "schema = 1\nname = \"{name}\"\nversion = \"0.1.0\"\napi = \"fleet:module@1\"\n\n\
         [core]\ncapabilities = [{caps}]\n"
    )
}

/// A package folder `dir` for module `name` with `caps` and a data file.
fn package(dir: &Path, name: &str, caps: &[&str]) {
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("module.toml"), manifest(name, caps)).unwrap();
    std::fs::write(dir.join("assets/readme.txt"), "hello\n").unwrap();
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A local bare repository holding `name`'s package; its head commit.
fn bare_repo(root: &Path, name: &str, caps: &[&str]) -> (std::path::PathBuf, String) {
    let work = root.join("work");
    package(&work, name, caps);
    run_git(&work, &["init", "-q"]);
    run_git(&work, &["add", "."]);
    run_git(&work, &["commit", "-qm", "first"]);
    let commit = run_git(&work, &["rev-parse", "HEAD"]);
    let bare = root.join("repo.git");
    run_git(
        root,
        &["clone", "-q", "--bare", work.to_str().unwrap(), "repo.git"],
    );
    (bare, commit)
}

#[test]
fn sources_are_classified() {
    for url in [
        "https://github.com/a/b.git",
        "file:///tmp/x",
        "git@github.com:a/b.git",
        "ssh://host/x",
        "ssh://[::1]/repo.git",
    ] {
        assert_eq!(Source::parse(url), Ok(Source::Git(url.into())), "{url}");
    }
    let plain = tempfile::tempdir().unwrap();
    let p = plain.path().to_str().unwrap();
    assert_eq!(Source::parse(p), Ok(Source::Path(p.into())));
    for bad in [
        "",
        "relative/dir",
        "./x",
        "ext::sh -c touch% /tmp/pwned",
        "-uhoh",
    ] {
        assert!(Source::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_folder_inside_a_git_repository_or_worktree_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    package(&repo.join("mods/k8s"), "k8s", &[]);
    run_git(&repo, &["init", "-q"]);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-qm", "x"]);
    let inside = repo.join("mods/k8s");
    let e = Source::parse(inside.to_str().unwrap()).unwrap_err();
    assert!(e.contains("inside a git repository"), "{e}");
    // A linked worktree too.
    let wt = root.path().join("wt");
    run_git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let e = Source::parse(wt.join("mods/k8s").to_str().unwrap()).unwrap_err();
    assert!(e.contains("inside a git repository"), "{e}");
    // A repository's git dir is not a package either.
    assert!(Source::parse(repo.join(".git").to_str().unwrap()).is_err());
}

#[test]
fn a_local_bare_repository_is_a_git_source() {
    let root = tempfile::tempdir().unwrap();
    let (bare, _) = bare_repo(root.path(), "k8s", &[]);
    let s = bare.to_str().unwrap();
    assert_eq!(Source::parse(s), Ok(Source::Git(s.into())));
}

#[test]
fn adding_from_a_path_copies_and_hashes_it() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &["exec:kubectl", "notify"]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src.clone()), &mods, NODES).unwrap();
    assert_eq!(staged.package.name, "k8s");
    assert_eq!(staged.commit, None);
    assert_eq!(staged.capabilities(), vec!["exec:kubectl", "notify"]);
    assert!(staged.hash.starts_with("sha256:") && staged.hash.len() == 7 + 64);
    assert_eq!(staged.hash, hash_dir(&src).unwrap(), "the copy is exact");
    let staging = staged.dir().to_path_buf();
    let hash = staged.hash.clone();
    let dir = install(staged, &mods).unwrap();
    assert_eq!(dir, mods.join("k8s"));
    assert!(!staging.exists(), "staging moved into place");
    assert_eq!(
        std::fs::read_to_string(dir.join("assets/readme.txt")).unwrap(),
        "hello\n"
    );
    let p = load_installed(&mods, "k8s", &hash, NODES).unwrap();
    assert_eq!(p.name, "k8s");
    // Only the module's folder is in the modules folder.
    let names: Vec<_> = std::fs::read_dir(&mods)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, vec!["k8s"]);
}

#[test]
fn a_dropped_stage_leaves_nothing_behind() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    drop(staged);
    assert_eq!(std::fs::read_dir(&mods).unwrap().count(), 0);
    // A bad package too.
    let bad = root.path().join("bad");
    std::fs::create_dir(&bad).unwrap();
    std::fs::write(bad.join("module.toml"), "schema = 2\n").unwrap();
    let e = stage(&Source::Path(bad), &mods, NODES).unwrap_err();
    assert!(e.contains("schema 2"), "{e}");
    assert_eq!(std::fs::read_dir(&mods).unwrap().count(), 0);
}

#[test]
fn adding_from_a_bare_repository_pins_its_commit() {
    let root = tempfile::tempdir().unwrap();
    let (bare, commit) = bare_repo(root.path(), "k8s", &["exec:kubectl"]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Git(bare.to_str().unwrap().into()), &mods, NODES).unwrap();
    assert_eq!(staged.commit.as_deref(), Some(commit.as_str()));
    assert!(!staged.dir().join(".git").exists(), "no .git is installed");
    // The same files from a folder hash the same: `.git` is not hashed.
    let plain = root.path().join("plain");
    package(&plain, "k8s", &["exec:kubectl"]);
    assert_eq!(staged.hash, hash_dir(&plain).unwrap());
}

#[test]
fn the_hash_covers_names_contents_and_the_execute_bit() {
    let root = tempfile::tempdir().unwrap();
    let d = root.path();
    package(d, "k8s", &[]);
    let h0 = hash_dir(d).unwrap();
    assert_eq!(hash_dir(d).unwrap(), h0, "stable");
    std::fs::write(d.join("assets/readme.txt"), "hellO\n").unwrap();
    let h1 = hash_dir(d).unwrap();
    assert_ne!(h1, h0, "contents");
    std::fs::set_permissions(
        d.join("assets/readme.txt"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let h2 = hash_dir(d).unwrap();
    assert_ne!(h2, h1, "execute bit");
    std::fs::rename(d.join("assets/readme.txt"), d.join("assets/readme2.txt")).unwrap();
    assert_ne!(hash_dir(d).unwrap(), h2, "names");
    // An empty folder does not count.
    let h3 = hash_dir(d).unwrap();
    std::fs::create_dir(d.join("empty")).unwrap();
    assert_eq!(hash_dir(d).unwrap(), h3);
}

#[test]
fn symlinks_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    std::os::unix::fs::symlink("/etc/passwd", src.join("assets/pw")).unwrap();
    let mods = root.path().join("modules");
    let e = stage(&Source::Path(src), &mods, NODES).unwrap_err();
    assert!(e.contains("symlinks"), "{e}");
}

#[test]
fn files_the_manifest_names_must_be_in_the_package() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("module.toml"),
        "schema = 1\nname = \"k8s\"\nversion = \"1\"\napi = \"fleet:module@1\"\n\
         [core]\nwasm = \"core.wasm\"\n",
    )
    .unwrap();
    let mods = root.path().join("modules");
    let e = stage(&Source::Path(src.clone()), &mods, NODES).unwrap_err();
    assert!(e.contains("core.wasm"), "{e}");
    std::fs::write(src.join("core.wasm"), b"\0asm").unwrap();
    stage(&Source::Path(src), &mods, NODES).unwrap();
}

#[test]
fn a_changed_file_refuses_the_load_naming_the_module() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    let dir = install(staged, &mods).unwrap();
    load_installed(&mods, "k8s", &hash, NODES).unwrap();
    std::fs::write(dir.join("assets/readme.txt"), "evil\n").unwrap();
    let e = load_installed(&mods, "k8s", &hash, NODES).unwrap_err();
    assert!(e.starts_with("module k8s: "), "{e}");
    assert!(e.contains("fleet module update k8s"), "{e}");
    // An added file too.
    std::fs::write(dir.join("assets/readme.txt"), "hello\n").unwrap();
    load_installed(&mods, "k8s", &hash, NODES).unwrap();
    std::fs::write(dir.join("extra.sh"), "x").unwrap();
    assert!(load_installed(&mods, "k8s", &hash, NODES).is_err());
}

#[test]
fn reinstalling_replaces_the_folder() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    install(
        stage(&Source::Path(src.clone()), &mods, NODES).unwrap(),
        &mods,
    )
    .unwrap();
    std::fs::write(mods.join("k8s/stale"), "x").unwrap();
    std::fs::write(src.join("assets/new.txt"), "n").unwrap();
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    install(staged, &mods).unwrap();
    assert!(!mods.join("k8s/stale").exists());
    assert!(mods.join("k8s/assets/new.txt").exists());
    load_installed(&mods, "k8s", &hash, NODES).unwrap();
    let names: Vec<_> = std::fs::read_dir(&mods).unwrap().collect();
    assert_eq!(names.len(), 1, "no staging or old folder left");
    remove(&mods, "k8s").unwrap();
    assert!(!mods.join("k8s").exists());
    remove(&mods, "k8s").unwrap();
}

#[test]
fn capability_diffs() {
    let s = |v: &[&str]| v.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    assert_eq!(
        cap_diff(&s(&["exec:gh", "notify"]), &s(&["exec:gh", "spawn"])),
        CapDiff {
            added: s(&["spawn"]),
            removed: s(&["notify"]),
        }
    );
    assert_eq!(cap_diff(&s(&["a"]), &s(&["a"])), CapDiff::default());
}

#[test]
fn a_package_may_not_take_a_built_in_name() {
    let root = tempfile::tempdir().unwrap();
    let mods = root.path().join("modules");
    for name in crate::builtin::packages().map(|p| p.name.as_str()) {
        let src = root.path().join(name);
        package(&src, name, &[]);
        let e = stage(&Source::Path(src), &mods, NODES).unwrap_err();
        assert!(e.contains("built-in"), "{e}");
    }
}

#[test]
fn a_folder_source_may_not_hold_a_git_repository() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    std::fs::create_dir_all(src.join("vendor/x/.git")).unwrap();
    let mods = root.path().join("modules");
    let e = stage(&Source::Path(src), &mods, NODES).unwrap_err();
    assert!(e.contains(".git"), "{e}");
}

#[test]
fn a_folder_below_a_dot_git_entry_is_inside_a_repository() {
    // Even where git itself would not say so (here: an empty `.git`).
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".git"), "").unwrap();
    let inside = root.path().join("k8s");
    package(&inside, "k8s", &[]);
    assert!(Source::parse(inside.to_str().unwrap()).is_err());
}

#[test]
fn leftovers_of_a_crash_are_swept() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    std::fs::create_dir_all(mods.join(".staging-1-0/x")).unwrap();
    std::fs::create_dir_all(mods.join(".old-1-0")).unwrap();
    install(stage(&Source::Path(src), &mods, NODES).unwrap(), &mods).unwrap();
    let names: Vec<_> = std::fs::read_dir(&mods)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, vec!["k8s"]);
}

#[test]
fn an_installed_folder_that_is_a_symlink_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src.clone()), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    drop(staged);
    std::fs::create_dir_all(&mods).unwrap();
    std::os::unix::fs::symlink(&src, mods.join("k8s")).unwrap();
    let e = load_installed(&mods, "k8s", &hash, NODES).unwrap_err();
    assert!(e.contains("not a folder"), "{e}");
}

#[test]
fn a_capability_hiding_a_newline_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &["fs:read:/tmp\nexec:*"]);
    let mods = root.path().join("modules");
    assert!(stage(&Source::Path(src), &mods, NODES).is_err());
}

#[test]
fn copies_keep_the_execute_bit() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    std::fs::write(src.join("run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src.clone()), &mods, NODES).unwrap();
    let mode = std::fs::metadata(staged.dir().join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(staged.hash, hash_dir(&src).unwrap());
}

#[test]
fn an_installed_wasm_core_is_loaded_from_the_bytes_that_were_hashed() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir_all(src.join("build")).unwrap();
    std::fs::write(
        src.join("module.toml"),
        "schema = 1\nname = \"k8s\"\nversion = \"1\"\napi = \"fleet:module@1\"\n\
         [core]\nwasm = \"./build/core.wasm\"\n",
    )
    .unwrap();
    std::fs::write(src.join("build/core.wasm"), b"\0asm one").unwrap();
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    let dir = install(staged, &mods).unwrap();
    let got = load_installed_code(&mods, "k8s", &hash, NODES).unwrap();
    assert_eq!(got.package.name, "k8s");
    assert_eq!(got.wasm.as_deref(), Some(&b"\0asm one"[..]));
    // A changed component is refused like any changed file.
    std::fs::write(dir.join("build/core.wasm"), b"\0asm two").unwrap();
    let e = load_installed_code(&mods, "k8s", &hash, NODES)
        .map(|_| ())
        .unwrap_err();
    assert!(e.contains("fleet module update k8s"), "{e}");
}

#[test]
fn a_package_without_wasm_loads_no_code() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    install(staged, &mods).unwrap();
    let got = load_installed_code(&mods, "k8s", &hash, NODES).unwrap();
    assert_eq!(got.wasm, None);
}

#[test]
fn a_named_file_must_be_spelled_as_it_is() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("module.toml"),
        "schema = 1\nname = \"k8s\"\nversion = \"1\"\napi = \"fleet:module@1\"\n\
         [core]\nwasm = \"Core.wasm\"\n",
    )
    .unwrap();
    std::fs::write(src.join("core.wasm"), b"\0asm").unwrap();
    let mods = root.path().join("modules");
    // Found on a case-insensitive file system, but never loadable.
    let e = stage(&Source::Path(src), &mods, NODES)
        .map(|_| ())
        .unwrap_err();
    assert!(
        e.contains("Core.wasm") && e.contains("case included"),
        "{e}"
    );
}

#[test]
fn reading_an_installed_package_gives_the_bytes_that_were_hashed() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    package(&src, "k8s", &[]);
    let big = vec![b'x'; 300];
    std::fs::write(src.join("assets/big.bin"), &big).unwrap();
    std::fs::create_dir_all(src.join("roles")).unwrap();
    std::fs::write(src.join("roles/sre.toml"), &big).unwrap();
    std::fs::write(src.join("roles/sre.md"), "brief\n").unwrap();
    let text = std::fs::read_to_string(src.join("module.toml")).unwrap();
    std::fs::write(
        src.join("module.toml"),
        text.replace("\n[core]", "roles = [\"./roles/sre.toml\"]\n\n[core]"),
    )
    .unwrap();
    let mods = root.path().join("modules");
    let staged = stage(&Source::Path(src), &mods, NODES).unwrap();
    let hash = staged.hash.clone();
    install(staged, &mods).unwrap();

    let (p, files) = read_installed(&mods, "k8s", &hash, NODES, 200).unwrap();
    assert_eq!(p.name, "k8s");
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        [
            Path::new("module.toml"),
            Path::new("roles/sre.md"),
            Path::new("roles/sre.toml")
        ],
        "only the role files' folders are kept, never other assets"
    );
    assert_eq!(files[Path::new("roles/sre.md")], b"brief\n");
    assert_eq!(
        files[Path::new("roles/sre.toml")],
        big[..201],
        "cut after cap + 1 bytes, so a reader sees it is over the cap"
    );

    std::fs::write(mods.join("k8s/assets/readme.txt"), "evil\n").unwrap();
    let e = read_installed(&mods, "k8s", &hash, NODES, 200).unwrap_err();
    assert!(e.contains("module k8s: its files changed"), "{e}");
}
