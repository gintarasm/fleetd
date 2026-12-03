use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

const STATE: &str = "/home/u/.fleet";
const REPO: &str = "/w/repo";

fn ctx<'a>(lookup: Option<&'a Path>, dirs: &'a [PathBuf]) -> Context<'a> {
    Context {
        state_dir: Path::new(STATE),
        lookup_dir: lookup,
        program_dirs: dirs,
        modules: Ok(&[]),
    }
}

fn user_file(fs: FakeFs, name: &str, text: &str) -> FakeFs {
    fs.file(format!("{STATE}/roles/{name}.toml"), text)
}

fn project_file(fs: FakeFs, name: &str, text: &str) -> FakeFs {
    fs.file(format!("{REPO}/.fleet/roles/{name}.toml"), text)
}

fn repo(fs: FakeFs) -> FakeFs {
    fs.dir(format!("{REPO}/.git"))
        .dir(format!("{REPO}/src/deep"))
}

/// Loads `text` as the user role `name` (or the project role, with
/// `project`), returning the role.
fn load(name: &str, text: &str, project: bool) -> Role {
    let fs = if project {
        project_file(repo(FakeFs::new()), name, text)
    } else {
        user_file(FakeFs::new(), name, text)
    };
    let lookup = Path::new(REPO);
    let listing = list(&fs, &ctx(Some(lookup), &[]));
    listing
        .roles
        .into_iter()
        .find(|r| r.name == name)
        .expect("listed")
}

fn error_of(text: &str) -> String {
    load("r", text, false).error.unwrap_or_default()
}

fn project_error_of(text: &str) -> String {
    load("r", text, true).error.unwrap_or_default()
}

const OK: &str = "program = [\"claude\"]\n";

#[test]
fn a_full_role_loads_with_every_field() {
    let fs = user_file(
        FakeFs::new(),
        "reviewer",
        r#"
        # comments are fine
        description  = "Reviews a PR branch, never pushes"
        program      = ["claude", "--model", "opus"]
        instructions = "reviewer.md"
        cwd          = "~/Developer/fleetd"
        worktree     = true
        labels       = { project = "fleetd" }
        env          = { RUST_LOG = "info" }
        name         = "reviewer-{pr}-{n}"
        vars         = ["pr"]
        spawnable_by = ["user", "overseer"]
        manages      = "descendants"
        "#,
    )
    .file(format!("{STATE}/roles/reviewer.md"), "Review PR {pr}.");
    let r = resolve(&fs, &ctx(None, &[]), "reviewer").unwrap();
    assert_eq!(r.error, None);
    assert_eq!(r.source, Source::User);
    assert_eq!(
        r.path.as_deref(),
        Some(Path::new("/home/u/.fleet/roles/reviewer.toml"))
    );
    assert_eq!(r.instructions.as_deref(), Some("Review PR {pr}."));
    let s = &r.spec;
    assert_eq!(s.title, "reviewer");
    assert_eq!(s.description, "Reviews a PR branch, never pushes");
    assert_eq!(s.program, ["claude", "--model", "opus"]);
    assert_eq!(s.instructions_file.as_deref(), Some("reviewer.md"));
    assert!(s.has_instructions);
    assert_eq!(s.cwd.as_deref(), Some("~/Developer/fleetd"));
    assert!(s.worktree);
    assert_eq!(s.labels["project"], "fleetd");
    assert_eq!(s.env["RUST_LOG"], "info");
    assert_eq!(s.name_pattern.as_deref(), Some("reviewer-{pr}-{n}"));
    assert_eq!(s.vars, ["pr"]);
    assert_eq!(
        s.spawnable_by,
        SpawnableBy::Only(vec!["user".into(), "overseer".into()])
    );
    assert_eq!(s.manages, Manages::Descendants);
    // And as the proto has it.
    let p = r.to_proto();
    let spec = p.spec.unwrap();
    assert_eq!(spec.name, "reviewer");
    assert_eq!(spec.spawnable_by, ["user", "overseer"]);
    assert_eq!(p.source, fleet_proto::RoleSource::RoleUser as i32);
    assert_eq!(p.error, "");
    assert_eq!(p.shadowed_by, fleet_proto::RoleSource::Unspecified as i32);
}

#[test]
fn a_minimal_role_takes_the_defaults() {
    let r = load("r", OK, false);
    assert_eq!(r.error, None);
    assert_eq!(r.spec.spawnable_by, SpawnableBy::Any);
    assert_eq!(r.spec.manages, Manages::Descendants);
    assert!(!r.spec.has_instructions);
    assert_eq!(r.instructions, None);
    assert_eq!(r.to_proto().spec.unwrap().spawnable_by, ["any"]);
}

#[test]
fn role_names() {
    for good in ["a", "coder", "Coder.v2", "x_y-z", "9lives", &"a".repeat(64)] {
        assert_eq!(check_role_name(good), Ok(()), "{good}");
    }
    let shape = |n: &str| {
        format!(
            "role name {n:?} must be 1 to 64 letters, digits, '.', '_' or '-', starting with a \
             letter or digit"
        )
    };
    for bad in ["", "-x", ".x", "_x", "a b", "a/b", "é", &"a".repeat(65)] {
        assert_eq!(check_role_name(bad), Err(shape(bad)), "{bad}");
    }
    assert_eq!(
        check_role_name("user"),
        Err("role name \"user\" is reserved (spawnable_by uses it)".into())
    );
    assert!(check_role_name("any").is_err());
    // A file with a bad stem is listed with the error.
    assert_eq!(load("a b", OK, false).error, Some(shape("a b")));
    assert!(load("user", OK, false).error.unwrap().contains("reserved"));
}

#[test]
fn unknown_keys_fail_closed() {
    assert_eq!(
        error_of("program = [\"claude\"]\nsupervise = { restart = \"always\" }\n"),
        "unknown key \"supervise\""
    );
    assert_eq!(
        error_of("program = [\"claude\"]\ngrants = []\n"),
        "unknown key \"grants\""
    );
}

#[test]
fn invalid_toml_names_its_line() {
    let e = error_of("program = [\"claude\"]\nname = \n");
    assert!(e.starts_with("invalid TOML at line 2: "), "{e}");
}

#[test]
fn program() {
    assert_eq!(error_of("description = \"x\"\n"), "program is missing");
    let msg = "program must be a non-empty array of non-empty strings";
    for bad in [
        "program = []",
        "program = \"claude\"",
        "program = [\"\"]",
        "program = [1]",
    ] {
        assert_eq!(error_of(bad), msg, "{bad}");
    }
    assert_eq!(error_of("program = [\"sh\", \"-c\", \"x\"]"), "");
}

#[test]
fn instructions_file_and_text() {
    let fs = |text: &str, md: Option<&[u8]>| {
        let mut fs = user_file(FakeFs::new(), "r", text);
        if let Some(md) = md {
            fs = fs.file(format!("{STATE}/roles/sub/r.md"), md);
        }
        fs
    };
    let get = |fs: FakeFs| resolve(&fs, &ctx(None, &[]), "r").unwrap();
    // A file in a subfolder of the role's folder.
    let r = get(fs(
        "program = [\"c\"]\ninstructions = \"sub/r.md\"",
        Some(b"hi"),
    ));
    assert_eq!((r.error, r.instructions.as_deref()), (None, Some("hi")));
    // Missing.
    let r = get(fs("program = [\"c\"]\ninstructions = \"sub/r.md\"", None));
    assert_eq!(
        r.error.as_deref(),
        Some("instructions file \"sub/r.md\": not found")
    );
    assert!(r.spec.has_instructions);
    // Outside the folder.
    for bad in ["/etc/passwd", "../r.md", "sub/../../r.md", "", "."] {
        let r = get(fs(
            &format!("program = [\"c\"]\ninstructions = {:?}", bad),
            Some(b"hi"),
        ));
        assert_eq!(
            r.error,
            Some(format!(
                "instructions {bad:?} must be a relative path in the role's folder (no absolute \
                 path, no ..)"
            ))
        );
    }
    // The 64 KiB cap, inclusive.
    let big = vec![b'a'; MAX_INSTRUCTIONS_BYTES];
    let r = get(fs(
        "program = [\"c\"]\ninstructions = \"sub/r.md\"",
        Some(&big),
    ));
    assert_eq!(r.error, None);
    let bigger = vec![b'a'; MAX_INSTRUCTIONS_BYTES + 1];
    let r = get(fs(
        "program = [\"c\"]\ninstructions = \"sub/r.md\"",
        Some(&bigger),
    ));
    assert_eq!(
        r.error.as_deref(),
        Some("instructions file \"sub/r.md\": instructions are over 64 KiB")
    );
    let r = get(fs(
        "program = [\"c\"]\ninstructions = \"sub/r.md\"",
        Some(b"\xff"),
    ));
    assert_eq!(
        r.error.as_deref(),
        Some("instructions file \"sub/r.md\": instructions are not UTF-8")
    );
    // Inline.
    let r = load(
        "r",
        "program = [\"c\"]\ninstructions_text = \"be {brief}\"",
        false,
    );
    assert_eq!(
        (r.error, r.instructions.as_deref()),
        (None, Some("be {brief}"))
    );
    assert_eq!(r.spec.instructions_file, None);
    assert!(r.spec.has_instructions);
    let long = format!(
        "program = [\"c\"]\ninstructions_text = \"{}\"",
        "a".repeat(MAX_INSTRUCTIONS_BYTES + 1)
    );
    assert_eq!(error_of(&long), "instructions_text is over 64 KiB");
    // Not both.
    assert_eq!(
        error_of("program = [\"c\"]\ninstructions = \"a.md\"\ninstructions_text = \"x\""),
        "set instructions or instructions_text, not both"
    );
}

#[test]
fn var_names() {
    let with = |vars: &str| error_of(&format!("program = [\"c\"]\nvars = {vars}"));
    assert_eq!(with("[\"pr\", \"_x\", \"a9_\"]"), "");
    assert_eq!(with("\"pr\""), "vars must be an array of strings");
    assert_eq!(
        with("[\"Pr\"]"),
        "var name \"Pr\" must match [a-z_][a-z0-9_]{0,31}"
    );
    assert_eq!(
        with(&format!("[\"{}\"]", "a".repeat(33))),
        format!(
            "var name \"{}\" must match [a-z_][a-z0-9_]{{0,31}}",
            "a".repeat(33)
        )
    );
    assert_eq!(
        with("[\"n\"]"),
        "var name \"n\" is reserved ({n} numbers the agent's name)"
    );
    assert_eq!(with("[\"a\", \"a\"]"), "var \"a\" is listed twice");
    let many: Vec<String> = (0..17).map(|i| format!("\"v{i}\"")).collect();
    assert_eq!(with(&format!("[{}]", many.join(","))), "at most 16 vars");
}

#[test]
fn name_pattern() {
    let with = |rest: &str| error_of(&format!("program = [\"c\"]\n{rest}"));
    assert_eq!(with("name = \"reviewer-{n}\""), "");
    assert_eq!(with("vars = [\"pr\"]\nname = \"pr-{pr}\""), "");
    // An undeclared placeholder stays literal, and braces are allowed.
    assert_eq!(with("name = \"x-{other}\""), "");
    assert_eq!(with("name = \"\""), "name \"\": a name must not be empty");
    assert_eq!(
        with("name = \"{n}\""),
        "name \"{n}\": \"1\" reads as an id: a name must not be all digits"
    );
    assert_eq!(
        with(&format!("name = \"{}\"", "a".repeat(65))),
        format!(
            "name \"{}\": a name is at most 64 characters",
            "a".repeat(65)
        )
    );
}

#[test]
fn labels() {
    let with = |labels: &str| error_of(&format!("program = [\"c\"]\nlabels = {labels}"));
    assert_eq!(with("{ role = \"x\", \"a.b\" = \"y\" }"), "");
    assert_eq!(with("[\"a\"]"), "labels must be a table of strings");
    assert_eq!(with("{ a = 1 }"), "labels must be a table of strings");
    assert_eq!(
        with("{ \"fleet.role\" = \"overseer\" }"),
        "label key \"fleet.role\" is reserved (prefix \"fleet.\")"
    );
    assert_eq!(
        with("{ name = \"x\" }"),
        "label \"name\" is not allowed: set the name pattern (name = …)"
    );
    assert_eq!(
        with("{ \"\" = \"x\" }"),
        "label key \"\" must be 1 to 64 bytes"
    );
    assert_eq!(
        with(&format!("{{ k = \"{}\" }}", "v".repeat(257))),
        "label \"k\": value longer than 256 bytes"
    );
    let many: Vec<String> = (0..65).map(|i| format!("k{i} = \"v\"")).collect();
    assert_eq!(
        with(&format!("{{ {} }}", many.join(", "))),
        "at most 64 labels"
    );
}

#[test]
fn env() {
    let with = |env: &str| error_of(&format!("program = [\"c\"]\nenv = {env}"));
    assert_eq!(with("{ RUST_LOG = \"info\", _x9 = \"\" }"), "");
    assert_eq!(
        with("{ FLEET_AGENT_TOKEN = \"x\" }"),
        "env key \"FLEET_AGENT_TOKEN\" is reserved (FLEET_* is fleetd's)"
    );
    assert_eq!(
        with("{ \"9X\" = \"x\" }"),
        "env key \"9X\" must match [A-Za-z_][A-Za-z0-9_]*"
    );
    assert_eq!(
        with("{ \"A-B\" = \"x\" }"),
        "env key \"A-B\" must match [A-Za-z_][A-Za-z0-9_]*"
    );
    assert_eq!(
        with(&format!("{{ K = \"{}\" }}", "v".repeat(4097))),
        "env \"K\": value over 4 KiB"
    );
    assert_eq!(
        with("{ K = \"a\\u0000b\" }"),
        "env \"K\": value contains NUL"
    );
    let many: Vec<String> = (0..65).map(|i| format!("K{i} = \"v\"")).collect();
    assert_eq!(
        with(&format!("{{ {} }}", many.join(", "))),
        "at most 64 env entries"
    );
}

#[test]
fn cwd() {
    let with = |cwd: &str, project: bool| {
        let text = format!("program = [\"c\"]\ncwd = {cwd:?}");
        if project {
            project_error_of(&text)
        } else {
            error_of(&text)
        }
    };
    for ok in ["/w/x", "~", "~/Developer/fleetd"] {
        assert_eq!(with(ok, false), "", "{ok}");
        assert_eq!(with(ok, true), "", "{ok}");
    }
    assert_eq!(
        with("crates/fleet-gui", false),
        "cwd \"crates/fleet-gui\" must be absolute or start with ~/"
    );
    assert_eq!(
        with("~other/x", false),
        "cwd \"~other/x\" must be absolute or start with ~/"
    );
    // A project role's cwd may be relative to the checkout.
    assert_eq!(with("crates/fleet-gui", true), "");
    assert_eq!(
        with("~other", true),
        "cwd \"~other\" must be absolute, ~/…, or relative to the checkout"
    );
    assert_eq!(with("", false), "cwd must not be empty");
}

#[test]
fn description_worktree_and_types() {
    let with = |rest: &str| error_of(&format!("program = [\"c\"]\n{rest}"));
    assert_eq!(with(&format!("description = \"{}\"", "é".repeat(200))), "");
    assert_eq!(
        with(&format!("description = \"{}\"", "a".repeat(201))),
        "description is over 200 characters"
    );
    assert_eq!(with("description = 3"), "description must be a string");
    assert_eq!(with("worktree = \"yes\""), "worktree must be true or false");
    assert_eq!(
        with("ends_on_done = \"yes\""),
        "ends_on_done must be true or false"
    );
    assert_eq!(with("cwd = 1"), "cwd must be a string");
    assert_eq!(with("instructions = 1"), "instructions must be a string");
}

#[test]
fn ends_on_done_defaults_to_false() {
    let r = load("r", "program = [\"c\"]\nends_on_done = true\n", false);
    assert_eq!(r.error, None);
    assert!(r.spec.ends_on_done);
    assert!(r.to_proto().spec.unwrap().ends_on_done);
    // A project role may set it too: stopping itself grants no power.
    assert!(
        load("r", "program = [\"c\"]\nends_on_done = true\n", true)
            .spec
            .ends_on_done
    );
    let r = load("r", "program = [\"c\"]\n", false);
    assert!(!r.spec.ends_on_done);
    assert!(!r.to_proto().spec.unwrap().ends_on_done);
}

#[test]
fn spawnable_by() {
    let with = |s: &str| {
        load(
            "r",
            &format!("program = [\"c\"]\nspawnable_by = {s}"),
            false,
        )
    };
    assert_eq!(with("\"any\"").spec.spawnable_by, SpawnableBy::Any);
    assert_eq!(
        with("[\"user\", \"overseer\"]").spec.spawnable_by,
        SpawnableBy::Only(vec!["user".into(), "overseer".into()])
    );
    // Names are not resolved at load.
    assert_eq!(with("[\"not-yet\"]").error, None);
    let msg = "spawnable_by must be \"any\" or a non-empty list of \"user\" and role names";
    for bad in ["[]", "\"user\"", "\"all\"", "[1]", "true"] {
        assert_eq!(with(bad).error.as_deref(), Some(msg), "{bad}");
    }
    assert_eq!(
        with("[\"any\"]").error.as_deref(),
        Some("spawnable_by: \"any\" is not a role name")
    );
    assert_eq!(
        with("[\"a b\"]").error.as_deref(),
        Some("spawnable_by: \"a b\" is not a role name")
    );
    assert_eq!(
        with("[\"user\", \"user\"]").error.as_deref(),
        Some("spawnable_by: \"user\" is listed twice")
    );
}

#[test]
fn manages_fleet_only_in_a_user_only_user_role() {
    let text =
        |sb: &str| format!("program = [\"claude\"]\nspawnable_by = {sb}\nmanages = \"fleet\"\n");
    let r = load("overseer", &text("[\"user\"]"), false);
    assert_eq!(r.error, None);
    assert_eq!(r.spec.manages, Manages::Fleet);
    let need = "manages = \"fleet\" needs a user role with spawnable_by = [\"user\"]";
    assert_eq!(error_of(&text("\"any\"")), need);
    assert_eq!(error_of(&text("[\"user\", \"x\"]")), need);
    assert_eq!(error_of(&text("[\"x\"]")), need);
    assert_eq!(
        error_of("program = [\"claude\"]\nmanages = \"fleet\"\n"),
        need
    );
    assert_eq!(
        project_error_of(&text("[\"user\"]")),
        "project roles cannot set manages = \"fleet\""
    );
    assert_eq!(
        error_of("program = [\"c\"]\nmanages = \"all\""),
        "manages must be \"descendants\", \"project\" or \"fleet\""
    );
    assert_eq!(error_of("program = [\"c\"]\nmanages = \"descendants\""), "");
}

#[test]
fn project_manages_ok_in_user_role_with_user_spawnable_by() {
    let text =
        |sb: &str| format!("program = [\"claude\"]\nspawnable_by = {sb}\nmanages = \"project\"\n");
    for sb in ["[\"user\"]", "[\"user\", \"planner\"]", "[\"planner\"]"] {
        let r = load("overseer", &text(sb), false);
        assert_eq!(r.error, None, "{sb}");
        assert_eq!(r.spec.manages, Manages::Project, "{sb}");
        assert_eq!(
            r.to_proto().spec.unwrap().manages,
            fleet_proto::RoleManages::Project as i32
        );
    }
}

#[test]
fn manages_project_refused_in_project_role() {
    let text = "program = [\"claude\"]\nspawnable_by = [\"user\"]\nmanages = \"project\"\n";
    assert_eq!(
        project_error_of(text),
        "project roles cannot set manages = \"project\""
    );
    assert_eq!(load("p", text, true).spec.manages, Manages::Descendants);
}

#[test]
fn manages_project_refused_with_spawnable_by_any() {
    let need = "manages = \"project\" needs a user role whose spawnable_by is not \"any\"";
    assert_eq!(
        error_of("program = [\"claude\"]\nspawnable_by = \"any\"\nmanages = \"project\"\n"),
        need
    );
    // `spawnable_by` defaults to "any".
    assert_eq!(
        error_of("program = [\"claude\"]\nmanages = \"project\"\n"),
        need
    );
    assert_eq!(
        error_of("program = [\"c\"]\nmanages = \"all\""),
        "manages must be \"descendants\", \"project\" or \"fleet\""
    );
}

#[test]
fn a_broken_project_role_reports_descendants() {
    let r = load(
        "overseer",
        "program = [\"claude\"]\nspawnable_by = [\"user\"]\nmanages = \"project\"\nx = 1\n",
        false,
    );
    assert_eq!(r.error.as_deref(), Some("unknown key \"x\""));
    assert_eq!(r.spec.manages, Manages::Descendants);
    assert_eq!(
        r.to_proto().spec.unwrap().manages,
        fleet_proto::RoleManages::Descendants as i32
    );
}

#[test]
fn a_broken_role_keeps_what_could_be_read() {
    let r = load(
        "r",
        "description = \"half\"\nprogram = [\"claude\"]\nsupervise = 1\nvars = [\"a\"]\n",
        false,
    );
    assert_eq!(r.error.as_deref(), Some("unknown key \"supervise\""));
    assert_eq!(r.spec.description, "half");
    assert_eq!(r.spec.program, ["claude"]);
    assert_eq!(r.spec.vars, ["a"]);
    assert!(!r.is_usable());
    assert_eq!(r.to_proto().error, "unknown key \"supervise\"");
}

#[test]
fn one_broken_file_does_not_hide_the_others() {
    let fs = user_file(FakeFs::new(), "a", OK);
    let fs = user_file(fs, "b", "program = ");
    let fs = user_file(fs, "c", OK)
        .file(format!("{STATE}/roles/notes.md"), "not a role")
        .file(format!("{STATE}/roles/.hidden.toml"), "junk");
    let l = list(&fs, &ctx(None, &[]));
    let names: Vec<(&str, bool)> = l
        .roles
        .iter()
        .map(|r| (r.name.as_str(), r.error.is_none()))
        .collect();
    assert_eq!(names, [("a", true), ("b", false), ("c", true)]);
    assert!(l.errors.is_empty());
}

#[test]
fn caps_on_files_and_folders() {
    let big = format!("program = [\"c\"]\n#{}\n", "x".repeat(MAX_FILE_BYTES));
    let fs = user_file(user_file(FakeFs::new(), "big", &big), "ok", OK);
    let l = list(&fs, &ctx(None, &[]));
    assert_eq!(
        l.resolve("big").unwrap().error.as_deref(),
        Some("role file is over 256 KiB")
    );
    assert_eq!(l.resolve("ok").unwrap().error, None);
    let fs = user_file(FakeFs::new(), "bad", "\u{0}");
    let fs = fs.file(format!("{STATE}/roles/bin.toml"), b"\xff\xfe");
    let l = list(&fs, &ctx(None, &[]));
    assert_eq!(
        l.resolve("bin").unwrap().error.as_deref(),
        Some("role file is not UTF-8")
    );
    // A folder with too many entries is reported once and skipped.
    let mut fs = repo(FakeFs::new());
    for i in 0..=MAX_DIR_ENTRIES {
        fs = project_file(fs, &format!("r{i}"), OK);
    }
    let fs = user_file(fs, "mine", OK);
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &[]));
    assert_eq!(l.roles.len(), 1);
    assert_eq!(
        l.errors,
        [format!(
            "{REPO}/.fleet/roles: more than {MAX_DIR_ENTRIES} entries; its roles are skipped"
        )]
    );
    // A role file that is a folder is an error, not a hang.
    let fs = FakeFs::new().dir(format!("{STATE}/roles/d.toml"));
    let l = list(&fs, &ctx(None, &[]));
    assert!(
        l.resolve("d")
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .starts_with("cannot read the role file")
    );
}

#[test]
fn the_checkout_is_the_nearest_git_entry() {
    // A `.git` folder, found from below.
    let fs = repo(FakeFs::new());
    assert_eq!(
        find_checkout(&fs, Path::new("/w/repo/src/deep")),
        Some(PathBuf::from(REPO))
    );
    assert_eq!(
        find_checkout(&fs, Path::new(REPO)),
        Some(PathBuf::from(REPO))
    );
    assert_eq!(find_checkout(&fs, Path::new("/w")), None);
    assert_eq!(find_checkout(&fs, Path::new("w/repo")), None);
    // A linked worktree's `.git` file wins over the main checkout above it.
    let fs = fs.file("/w/repo/wt/b/.git", "gitdir: /w/repo/.git/worktrees/b");
    assert_eq!(
        find_checkout(&fs, Path::new("/w/repo/wt/b/x")),
        Some(PathBuf::from("/w/repo/wt/b"))
    );
    // And that worktree reads its own copy of the project roles.
    let fs = project_file(fs, "main-only", OK).file("/w/repo/wt/b/.fleet/roles/branch.toml", OK);
    let l = list(&fs, &ctx(Some(Path::new("/w/repo/wt/b")), &[]));
    let names: Vec<&str> = l.roles.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["branch"]);
    assert_eq!(l.checkout, Some(PathBuf::from("/w/repo/wt/b")));
    // No lookup dir: no project roles.
    let l = list(&fs, &ctx(None, &[]));
    assert!(l.roles.is_empty() && l.checkout.is_none());
}

#[test]
fn precedence_is_user_preset_builtin_project() {
    let bin = [PathBuf::from("/bin")];
    let fs = repo(FakeFs::new())
        .file("/bin/claude", "")
        .file("/bin/omp", "");
    // `claude` from all four sources; `omp` built-in and project; `reviewer`
    // user and project; `coder` project only.
    let fs = user_file(fs, "claude", OK);
    let fs = user_file(fs, "reviewer", OK);
    let fs = fs.file(
        format!("{STATE}/config.toml"),
        "[[gui.presets]]\nname = \"Claude\"\ncommand = [\"claude\"]\n\
         [[gui.presets]]\nname = \"Review\"\ncommand = [\"claude\", \"-p\"]\n",
    );
    let fs = project_file(fs, "claude", OK);
    let fs = project_file(fs, "omp", OK);
    let fs = project_file(fs, "reviewer", OK);
    let fs = project_file(fs, "coder", OK);
    // With presets set the built-ins are off: drop the config to see them.
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &bin));
    let rows: Vec<(&str, Source, Option<Source>)> = l
        .roles
        .iter()
        .map(|r| (r.name.as_str(), r.source, r.shadowed_by))
        .collect();
    assert_eq!(
        rows,
        [
            ("claude", Source::User, None),
            ("reviewer", Source::User, None),
            ("claude", Source::Project, Some(Source::User)),
            ("coder", Source::Project, None),
            ("omp", Source::Project, None),
            ("reviewer", Source::Project, Some(Source::User)),
            ("claude", Source::Preset, Some(Source::User)),
            ("review", Source::Preset, None),
        ]
    );
    assert!(l.presets_in_use);
    assert_eq!(l.resolve("claude").unwrap().source, Source::User);
    assert_eq!(l.resolve("coder").unwrap().source, Source::Project);
    assert!(l.resolve("nope").is_none());

    // Without presets: the built-ins are found, and beat the project.
    let fs2 = repo(FakeFs::new())
        .file("/bin/claude", "")
        .file("/bin/omp", "");
    let fs2 = project_file(fs2, "omp", OK);
    let fs2 = project_file(fs2, "claude-continue", OK);
    let l = list(&fs2, &ctx(Some(Path::new(REPO)), &bin));
    let rows: Vec<(&str, Source, Option<Source>)> = l
        .roles
        .iter()
        .map(|r| (r.name.as_str(), r.source, r.shadowed_by))
        .collect();
    assert_eq!(
        rows,
        [
            ("claude-continue", Source::Project, Some(Source::Builtin)),
            ("omp", Source::Project, Some(Source::Builtin)),
            ("claude", Source::Builtin, None),
            ("claude-continue", Source::Builtin, None),
            ("omp", Source::Builtin, None),
        ]
    );
    assert!(!l.presets_in_use);
    // A preset beats a built-in... but only when presets are set, which
    // turns the built-ins off; the preset still beats the project.
}

#[test]
fn a_broken_user_role_still_shadows_the_project_one() {
    // Fail closed: breaking the user's overseer must not let the
    // repository's take its name.
    let fs = user_file(repo(FakeFs::new()), "overseer", "program = ");
    let fs = project_file(fs, "overseer", OK);
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &[]));
    let r = l.resolve("overseer").unwrap();
    assert_eq!(r.source, Source::User);
    assert!(r.error.is_some());
    let p = l
        .roles
        .iter()
        .find(|r| r.source == Source::Project)
        .unwrap();
    assert_eq!(p.shadowed_by, Some(Source::User));
    assert!(!p.is_usable());
}

#[test]
fn builtins_are_the_programs_found() {
    let dirs = [PathBuf::from("/a"), PathBuf::from("/b")];
    let fs = FakeFs::new()
        .file("/b/codex", "")
        .file("/a/claude", "")
        .dir("/a/omp");
    let l = list(&fs, &ctx(None, &dirs));
    let rows: Vec<(&str, &str, Vec<String>)> = l
        .roles
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.spec.title.as_str(),
                r.spec.program.clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("claude", "Claude", vec!["claude".to_owned()]),
            (
                "claude-continue",
                "Claude (continue)",
                vec!["claude".to_owned(), "--continue".to_owned()]
            ),
            ("codex", "Codex", vec!["codex".to_owned()]),
        ]
    );
    for r in &l.roles {
        assert_eq!((r.path.as_ref(), r.error.as_ref()), (None, None));
        assert_eq!(r.spec.spawnable_by, SpawnableBy::Any);
    }
}

#[test]
fn presets_empty_turns_builtins_off() {
    let dirs = [PathBuf::from("/bin")];
    let fs = FakeFs::new()
        .file("/bin/claude", "")
        .file(format!("{STATE}/config.toml"), "[gui]\npresets = []\n");
    let l = list(&fs, &ctx(None, &dirs));
    assert!(l.roles.is_empty());
    assert!(l.presets_in_use);
    // Other [gui] keys leave them on.
    let fs = FakeFs::new()
        .file("/bin/claude", "")
        .file(format!("{STATE}/config.toml"), "[gui]\nfont_size = 14\n");
    let l = list(&fs, &ctx(None, &dirs));
    assert_eq!(l.roles.len(), 2);
    assert!(!l.presets_in_use);
}

#[test]
fn presets_are_roles_with_slugs_and_titles() {
    assert_eq!(
        slug("Claude (continue)").as_deref(),
        Some("claude-continue")
    );
    assert_eq!(slug("  Review: PRs!! ").as_deref(), Some("review-prs"));
    assert_eq!(slug("omp").as_deref(), Some("omp"));
    assert_eq!(slug("(*)"), None);
    let fs = FakeFs::new().file(
        format!("{STATE}/config.toml"),
        r#"
        [gui]
        font_size = 14
        [[gui.presets]]
        name = "Claude (continue)"
        command = ["claude", "--continue"]
        labels = { role = "worker" }
        [[gui.presets]]
        name = "Bad"
        command = []
        [[gui.presets]]
        name = "Labels"
        command = ["sh"]
        labels = { name = "x" }
        [[gui.presets]]
        name = "CLAUDE  continue"
        command = ["x"]
        [[gui.presets]]
        command = ["x"]
        [[gui.presets]]
        name = "Extra"
        command = ["x"]
        model = "opus"
        "#,
    );
    let l = list(&fs, &ctx(None, &[]));
    let rows: Vec<(&str, &str, Option<&str>)> = l
        .roles
        .iter()
        .map(|r| (r.name.as_str(), r.spec.title.as_str(), r.error.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "bad",
                "Bad",
                Some("command must be a non-empty array of non-empty strings")
            ),
            ("claude-continue", "Claude (continue)", None),
            (
                "claude-continue",
                "CLAUDE  continue",
                Some("another preset is also named \"claude-continue\"")
            ),
            ("extra", "Extra", Some("unknown key \"model\"")),
            (
                "labels",
                "Labels",
                Some("label \"name\" is not allowed: set the name pattern (name = …)")
            ),
            ("preset-5", "", Some("name is missing")),
        ]
    );
    let first = l.resolve("claude-continue").unwrap();
    assert_eq!(first.spec.program, ["claude", "--continue"]);
    assert_eq!(first.spec.labels["role"], "worker");
    assert_eq!(first.spec.spawnable_by, SpawnableBy::Any);
    assert_eq!(first.path, None);
    // A preset whose name a role file has: the file wins.
    let fs = user_file(fs, "claude-continue", OK);
    let l = list(&fs, &ctx(None, &[]));
    assert_eq!(l.resolve("claude-continue").unwrap().source, Source::User);
}

#[test]
fn a_broken_config_is_reported_and_built_ins_stay() {
    let dirs = [PathBuf::from("/bin")];
    let fs = FakeFs::new()
        .file("/bin/claude", "")
        .file(format!("{STATE}/config.toml"), "[gui\n");
    let l = list(&fs, &ctx(None, &dirs));
    assert_eq!(l.roles.len(), 2);
    assert_eq!(l.errors.len(), 1);
    assert!(l.errors[0].starts_with("config.toml: "), "{:?}", l.errors);
    let fs = FakeFs::new().file(format!("{STATE}/config.toml"), "[gui]\npresets = 3\n");
    let l = list(&fs, &ctx(None, &dirs));
    assert!(l.roles.is_empty());
    assert_eq!(
        l.errors,
        ["config.toml: gui.presets must be an array of tables"]
    );
}

#[test]
fn the_listing_as_proto() {
    let fs = user_file(repo(FakeFs::new()), "a", OK);
    let fs = project_file(fs, "a", "program = ");
    let l = list(&fs, &ctx(Some(Path::new("/w/repo/src")), &[]));
    let p = l.to_proto();
    assert_eq!(p.checkout, REPO);
    assert_eq!(p.roles.len(), 2);
    assert_eq!(
        p.roles[1].shadowed_by,
        fleet_proto::RoleSource::RoleUser as i32
    );
    assert_eq!(
        p.roles[1].source,
        fleet_proto::RoleSource::RoleProject as i32
    );
    assert!(!p.roles[1].error.is_empty());
    assert_eq!(p.roles[1].path, format!("{REPO}/.fleet/roles/a.toml"));
}

// Spawn-side pure functions.

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn substitution_touches_declared_vars_only() {
    let v = vars(&[("pr", "42"), ("x", "{pr}")]);
    assert_eq!(
        substitute("PR {pr}: fmt!(\"{}\", {y}) {pr", &v),
        "PR 42: fmt!(\"{}\", {y}) {pr"
    );
    // A value is not substituted again.
    assert_eq!(substitute("{x}", &v), "{pr}");
    assert_eq!(substitute("{{pr}}", &v), "{42}");
    assert_eq!(substitute("", &v), "");
    assert_eq!(substitute("é{pr}é", &v), "é42é");
}

#[test]
fn given_vars_are_checked() {
    let declared = ["issue".to_owned(), "pr".to_owned()];
    assert_eq!(
        check_given_vars("coder", &declared, &vars(&[("issue", "1"), ("pr", "2")])),
        Ok(())
    );
    assert_eq!(
        check_given_vars("coder", &declared, &vars(&[("issue", "1")])),
        Err("role coder needs --var pr=…".into())
    );
    assert_eq!(
        check_given_vars("coder", &declared, &vars(&[])),
        Err("role coder needs --var issue=… --var pr=…".into())
    );
    assert_eq!(
        check_given_vars(
            "coder",
            &declared,
            &vars(&[("issue", "1"), ("pr", "2"), ("x", "3")])
        ),
        Err("role coder has no var x (its vars: issue, pr)".into())
    );
    assert_eq!(
        check_given_vars("plain", &[], &vars(&[("x", "3")])),
        Err("role plain has no vars (given x)".into())
    );
    let one = ["v".to_owned()];
    assert_eq!(
        check_given_vars("r", &one, &vars(&[("v", "a\nb\tc")])),
        Ok(())
    );
    assert_eq!(
        check_given_vars("r", &one, &vars(&[("v", "a\u{1b}[2J")])),
        Err("var v: value has a control character".into())
    );
    let big = "x".repeat(MAX_VAR_VALUE_BYTES + 1);
    assert_eq!(
        check_given_vars("r", &one, &vars(&[("v", &big)])),
        Err("var v: value over 1 KiB".into())
    );
}

#[test]
fn n_numbers_the_name_among_live_agents() {
    let live = ["reviewer-1", "reviewer-2", "reviewer-4"];
    let taken = |n: &str| live.contains(&n);
    assert_eq!(expand_name("reviewer-{n}", &vars(&[]), taken), "reviewer-3");
    assert_eq!(
        expand_name("reviewer-{n}", &vars(&[]), |_| false),
        "reviewer-1"
    );
    assert_eq!(
        expand_name("pr-{pr}-{n}", &vars(&[("pr", "7")]), taken),
        "pr-7-1"
    );
    // No {n}: as substituted, even if taken.
    assert_eq!(expand_name("reviewer-1", &vars(&[]), taken), "reviewer-1");
}

#[test]
fn may_spawn_follows_the_table() {
    let any = SpawnableBy::Any;
    let user_only = SpawnableBy::Only(vec!["user".into()]);
    let user_overseer = SpawnableBy::Only(vec!["user".into(), "overseer".into()]);
    let overseer_only = SpawnableBy::Only(vec!["overseer".into()]);
    let overseer = Caller::Agent(Some(("overseer", Source::User)));
    let coder = Caller::Agent(Some(("coder", Source::Project)));
    let plain = Caller::Agent(None);
    for c in [Caller::User, overseer, coder, plain] {
        assert_eq!(may_spawn("r", Source::User, &any, c), Ok(()));
    }
    assert_eq!(
        may_spawn("r", Source::User, &user_only, Caller::User),
        Ok(())
    );
    assert_eq!(
        may_spawn("overseer", Source::User, &user_only, overseer),
        Err("role overseer is spawnable only by the user".into())
    );
    assert!(may_spawn("r", Source::User, &user_only, plain).is_err());
    assert_eq!(
        may_spawn("coder", Source::Project, &user_overseer, Caller::User),
        Ok(())
    );
    assert_eq!(
        may_spawn("coder", Source::Project, &user_overseer, overseer),
        Ok(())
    );
    assert_eq!(
        may_spawn("coder", Source::Project, &user_overseer, coder),
        Err("role coder is spawnable only by the user and overseer agents".into())
    );
    assert!(may_spawn("coder", Source::Project, &user_overseer, plain).is_err());
    // A list without "user": not even the user.
    assert_eq!(
        may_spawn("w", Source::User, &overseer_only, Caller::User),
        Err("role w is spawnable only by overseer agents".into())
    );
    assert_eq!(
        may_spawn("w", Source::User, &overseer_only, overseer),
        Ok(())
    );
    // A name in a user role's list matches only a user-side role.
    let project_overseer = Caller::Agent(Some(("overseer", Source::Project)));
    assert!(may_spawn("w", Source::User, &overseer_only, project_overseer).is_err());
    assert!(may_spawn("w", Source::Preset, &overseer_only, project_overseer).is_err());
    let preset_overseer = Caller::Agent(Some(("overseer", Source::Preset)));
    assert_eq!(
        may_spawn("w", Source::User, &overseer_only, preset_overseer),
        Ok(())
    );
    // A project role's list matches any source.
    assert_eq!(
        may_spawn("w", Source::Project, &overseer_only, project_overseer),
        Ok(())
    );
    // "user" in the list is not a role name an agent can have.
    let named_user = Caller::Agent(Some(("user", Source::User)));
    assert!(may_spawn("r", Source::User, &user_only, named_user).is_err());
}

#[test]
fn argv_per_program() {
    let s = |w: &[&str]| w.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        instructions_style("/usr/local/bin/claude"),
        Instructions::AppendSystemPrompt
    );
    assert_eq!(instructions_style("omp"), Instructions::AppendSystemPrompt);
    assert_eq!(instructions_style("codex"), Instructions::CodexDeveloper);
    assert_eq!(instructions_style("claude-x"), Instructions::FirstPrompt);
    assert_eq!(
        build_argv(
            &s(&["claude", "--continue"]),
            None,
            Some("be brief"),
            " fix it "
        )
        .unwrap(),
        s(&[
            "claude",
            "--continue",
            "--append-system-prompt",
            "be brief",
            "fix it"
        ])
    );
    assert_eq!(
        build_argv(&s(&["omp"]), None, Some("-x looks like a flag"), "").unwrap(),
        s(&["omp", "--append-system-prompt", "-x looks like a flag\n"])
    );
    assert_eq!(
        build_argv(&s(&["/bin/sh"]), None, Some("do X"), "task").unwrap(),
        s(&["/bin/sh", "do X\n\ntask"])
    );
    assert_eq!(
        build_argv(&s(&["/bin/sh"]), None, Some("do X"), "").unwrap(),
        s(&["/bin/sh", "do X"])
    );
    assert_eq!(
        build_argv(&s(&["claude"]), None, None, "task").unwrap(),
        s(&["claude", "task"])
    );
    assert_eq!(
        build_argv(&s(&["claude"]), None, Some("  "), "").unwrap(),
        s(&["claude"])
    );
    // codex: a TOML string that round-trips quotes, newlines and backslashes.
    let text = "say \"hi\"\nC:\\path 'q' \u{7f} ''' \"\"\"";
    let argv = build_argv(&s(&["codex"]), None, Some(text), "go").unwrap();
    assert_eq!(argv[..2], s(&["codex", "-c"]));
    assert_eq!(argv[3], "go");
    let value = argv[2].strip_prefix("developer_instructions=").unwrap();
    let parsed: toml::Table = format!("v = {value}").parse().unwrap();
    assert_eq!(parsed["v"].as_str(), Some(text));
}

#[test]
fn models_list_the_models_a_role_may_run() {
    let r = load(
        "r",
        "program = [\"claude\"]\nmodels = [\"opus\", \"claude-sonnet-5-5\", \"anthropic/x@v1:2+b_c\"]\n",
        false,
    );
    assert_eq!(r.error, None);
    assert_eq!(
        r.spec.models,
        ["opus", "claude-sonnet-5-5", "anthropic/x@v1:2+b_c"]
    );
    assert_eq!(r.to_proto().spec.unwrap().models, r.spec.models);
    // No key: no models.
    assert!(load("r", OK, false).spec.models.is_empty());
    // A project role may list models too.
    let p = load("r", "program = [\"codex\"]\nmodels = [\"gpt-5\"]\n", true);
    assert_eq!(p.error, None);
    let list = "models must be a non-empty array of model names";
    let bad = |m: &str| {
        format!("model {m:?} must be 1 to 128 of A-Z a-z 0-9 . _ : / @ + -, not starting with '-'")
    };
    for (models, want) in [
        ("[]", list.to_owned()),
        ("\"opus\"", list.to_owned()),
        ("[1]", list.to_owned()),
        (
            "[\"opus\", \"opus\"]",
            "models: \"opus\" is listed twice".to_owned(),
        ),
        ("[\"-x\"]", bad("-x")),
        ("[\"a b\"]", bad("a b")),
        ("[\"\"]", bad("")),
        ("[\"opus[1m]\"]", bad("opus[1m]")),
        // Bidi and zero-width characters could spoof a card or a listing.
        ("[\"opus\\u202e\"]", bad("opus\u{202e}")),
        ("[\"op\\u200bus\"]", bad("op\u{200b}us")),
        ("[\"ópus\"]", bad("ópus")),
    ] {
        let text = format!("program = [\"claude\"]\nmodels = {models}\n");
        assert_eq!(error_of(&text), want, "{models}");
    }
    let long = "m".repeat(MAX_MODEL_BYTES + 1);
    assert_eq!(
        error_of(&format!("program = [\"claude\"]\nmodels = [{long:?}]\n")),
        bad(&long)
    );
    // The program already names a model: refused, whichever spelling.
    for (program, flag) in [
        ("\"claude\", \"--model\", \"x\"", "--model"),
        ("\"claude\", \"--model=x\"", "--model"),
        ("\"omp\", \"--model\", \"x\"", "--model"),
        ("\"codex\", \"-m\", \"x\"", "-m"),
        ("\"codex\", \"-mx\"", "-m"),
        ("\"codex\", \"--model\", \"x\"", "--model"),
        ("\"codex\", \"--model=x\"", "--model"),
    ] {
        assert_eq!(
            error_of(&format!("program = [{program}]\nmodels = [\"y\"]\n")),
            format!("program already sets a model ({flag}); with models, fleetd passes it"),
            "{program}"
        );
    }
    // Without models, a program may name its own model as before.
    assert_eq!(
        load("r", "program = [\"claude\", \"--model\", \"x\"]\n", false).error,
        None
    );
    let many: Vec<String> = (0..=MAX_MODELS).map(|i| format!("\"m{i}\"")).collect();
    assert_eq!(
        error_of(&format!(
            "program = [\"claude\"]\nmodels = [{}]\n",
            many.join(", ")
        )),
        format!("at most {MAX_MODELS} models")
    );
    // A program fleetd does not know the model flag of.
    assert_eq!(
        error_of("program = [\"/bin/sh\"]\nmodels = [\"x\"]\n"),
        "models needs a program whose model flag fleetd knows (claude, codex, omp), not sh"
    );
}

#[test]
fn argv_with_a_model() {
    let s = |w: &[&str]| w.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert_eq!(model_flag("/usr/bin/claude"), Some("--model"));
    assert_eq!(model_flag("codex"), Some("-m"));
    assert_eq!(model_flag("omp"), Some("--model"));
    assert_eq!(model_flag("sh"), None);
    // A prompt that looks like an option still goes after `--`, the model
    // before it.
    assert_eq!(
        build_argv(&s(&["claude"]), Some("m"), None, "-prompt").unwrap(),
        s(&["claude", "--model", "m", "--", "-prompt"])
    );
    assert_eq!(
        build_argv(
            &s(&["claude", "--continue"]),
            Some("opus"),
            Some("be brief"),
            "go"
        )
        .unwrap(),
        s(&[
            "claude",
            "--continue",
            "--model",
            "opus",
            "--append-system-prompt",
            "be brief",
            "go"
        ])
    );
    assert_eq!(
        build_argv(&s(&["codex"]), Some("gpt-5"), None, "go").unwrap(),
        s(&["codex", "-m", "gpt-5", "go"])
    );
    assert_eq!(
        build_argv(&s(&["omp"]), Some("anthropic/sonnet"), None, "").unwrap(),
        s(&["omp", "--model", "anthropic/sonnet"])
    );
    assert_eq!(
        build_argv(&s(&["/bin/sh"]), Some("x"), None, "").unwrap_err(),
        "fleetd does not know how sh takes a model"
    );
}

// SaveRole.

fn spec(name: &str) -> fleet_proto::RoleSpec {
    fleet_proto::RoleSpec {
        name: name.into(),
        program: vec!["claude".into(), "--model".into(), "opus 4".into()],
        ..Default::default()
    }
}

#[test]
fn save_writes_a_role_the_loader_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec("coder");
    s.description = "Writes \"code\"".into();
    s.cwd = "~/w".into();
    s.worktree = true;
    s.labels = [
        ("project".to_string(), "fleetd".to_string()),
        ("a.b".to_string(), "c".to_string()),
    ]
    .into();
    s.env = [("RUST_LOG".to_string(), "info".to_string())].into();
    s.name_pattern = "coder-{issue}".into();
    s.vars = vec!["issue".into()];
    s.spawnable_by = vec!["user".into(), "overseer".into()];
    s.ends_on_done = true;
    // With models, the program may not name its own.
    s.program = vec!["claude".into(), "--continue".into()];
    s.models = vec!["opus".into(), "sonnet".into()];
    // Ignored: the daemon decides the instructions file.
    s.instructions_file = "elsewhere.md".into();
    let path = save_user_role(dir.path(), &s, "Fix issue {issue}.\n", false).unwrap();
    assert_eq!(path, dir.path().join("roles/coder.toml"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "description  = 'Writes \"code\"'\n\
         program      = [\"claude\", \"--continue\"]\n\
         models       = [\"opus\", \"sonnet\"]\n\
         instructions = \"coder.md\"\n\
         cwd          = \"~/w\"\n\
         worktree     = true\n\
         labels       = { \"a.b\" = \"c\", project = \"fleetd\" }\n\
         env          = { RUST_LOG = \"info\" }\n\
         name         = \"coder-{issue}\"\n\
         vars         = [\"issue\"]\n\
         spawnable_by = [\"user\", \"overseer\"]\n\
         ends_on_done = true\n"
    );
    let dirs: [PathBuf; 0] = [];
    let ctx = Context {
        state_dir: dir.path(),
        lookup_dir: None,
        program_dirs: &dirs,
        modules: Ok(&[]),
    };
    let r = resolve(&RealFs, &ctx, "coder").unwrap();
    assert_eq!(r.error, None);
    assert_eq!(r.instructions.as_deref(), Some("Fix issue {issue}.\n"));
    assert_eq!(r.spec.program, s.program);
    assert_eq!(r.spec.models, s.models);
    assert!(r.spec.ends_on_done);
    assert_eq!(r.spec.labels.len(), 2);
    assert!(r.spec.worktree);
    // No temp files are left.
    let names: Vec<String> = std::fs::read_dir(dir.path().join("roles"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut names = names;
    names.sort();
    assert_eq!(names, ["coder.md", "coder.toml"]);
}

#[test]
fn save_refuses_an_existing_name_unless_replace() {
    let dir = tempfile::tempdir().unwrap();
    save_user_role(dir.path(), &spec("r"), "", false).unwrap();
    assert_eq!(
        save_user_role(dir.path(), &spec("r"), "", false),
        Err("role \"r\" exists".into())
    );
    let mut s = spec("r");
    s.description = "new".into();
    save_user_role(dir.path(), &s, "", true).unwrap();
    let text = std::fs::read_to_string(dir.path().join("roles/r.toml")).unwrap();
    assert!(text.starts_with("description  = \"new\"\n"), "{text}");
    // No instructions, no `.md`, no instructions key.
    assert!(!text.contains("instructions"));
    assert!(!dir.path().join("roles/r.md").exists());
}

#[test]
fn save_checks_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec("bad");
    s.labels = [("fleet.role".to_string(), "x".to_string())].into();
    assert_eq!(
        save_user_role(dir.path(), &s, "text", false),
        Err("label key \"fleet.role\" is reserved (prefix \"fleet.\")".into())
    );
    let mut s = spec("o");
    s.manages = fleet_proto::RoleManages::Fleet as i32;
    assert_eq!(
        save_user_role(dir.path(), &s, "", false),
        Err("manages = \"fleet\" needs a user role with spawnable_by = [\"user\"]".into())
    );
    s.spawnable_by = vec!["user".into()];
    save_user_role(dir.path(), &s, "", false).unwrap();
    let text = std::fs::read_to_string(dir.path().join("roles/o.toml")).unwrap();
    assert!(
        text.ends_with("spawnable_by = [\"user\"]\nmanages      = \"fleet\"\n"),
        "{text}"
    );
    assert_eq!(
        save_user_role(dir.path(), &spec("a/b"), "", false).unwrap_err(),
        "role name \"a/b\" must be 1 to 64 letters, digits, '.', '_' or '-', starting with a \
         letter or digit"
    );
    let big = "x".repeat(MAX_INSTRUCTIONS_BYTES + 1);
    assert_eq!(
        save_user_role(dir.path(), &spec("big"), &big, false),
        Err("instructions file \"big.md\": instructions are over 64 KiB".into())
    );
    assert_eq!(
        save_user_role(
            dir.path(),
            &fleet_proto::RoleSpec {
                name: "e".into(),
                ..Default::default()
            },
            "",
            false
        ),
        Err("program must be a non-empty array of non-empty strings".into())
    );
    // Nothing of the refused ones was written.
    let mut names: Vec<String> = std::fs::read_dir(dir.path().join("roles"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["o.toml"]);
}

#[test]
fn save_writes_manages_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = spec("po");
    s.manages = fleet_proto::RoleManages::Project as i32;
    assert_eq!(
        save_user_role(dir.path(), &s, "", false),
        Err("manages = \"project\" needs a user role whose spawnable_by is not \"any\"".into())
    );
    s.spawnable_by = vec!["user".into()];
    save_user_role(dir.path(), &s, "", false).unwrap();
    let text = std::fs::read_to_string(dir.path().join("roles/po.toml")).unwrap();
    assert!(
        text.ends_with("spawnable_by = [\"user\"]\nmanages      = \"project\"\n"),
        "{text}"
    );
}

#[test]
fn real_fs_reads_files_not_fifos() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("f.toml");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    // Returns at once with an error instead of waiting for a writer.
    assert!(RealFs.read(&fifo, 10, None).is_err());
    std::fs::write(dir.path().join("a"), "abcdef").unwrap();
    assert_eq!(
        RealFs.read(&dir.path().join("a"), 3, None).unwrap(),
        b"abcd"
    );
    assert!(RealFs.read(dir.path(), 3, None).is_err());
    let names = RealFs.list(dir.path(), 10).unwrap();
    assert_eq!(names.len(), 2);
    assert!(RealFs.exists(&fifo) && !RealFs.is_file(&fifo));
    assert!(RealFs.is_file(&dir.path().join("a")));
}

// Review fixes.

#[test]
fn real_fs_confines_reads_to_the_folder() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let secret = base.join("secret");
    std::fs::write(&secret, "AWS_KEY").unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(base.join("outside/x.md"), "AWS_KEY").unwrap();
    let roles = base.join("roles");
    std::fs::create_dir(&roles).unwrap();
    std::fs::write(roles.join("ok.md"), "fine").unwrap();
    symlink(&secret, roles.join("s.md")).unwrap();
    symlink(base.join("outside"), roles.join("sub")).unwrap();
    let read = |p: &Path| RealFs.read(p, 100, Some(&roles));
    assert_eq!(read(&roles.join("ok.md")).unwrap(), b"fine");
    let e = read(&roles.join("s.md")).unwrap_err();
    assert_eq!(e.to_string(), "refused: a symlink");
    // A symlinked folder on the way: the file opened is outside.
    let e = read(&roles.join("sub/x.md")).unwrap_err();
    assert_eq!(
        e.to_string(),
        "refused: outside its folder (through a symlink)"
    );
    // Unconfined (config.toml), links are followed.
    assert_eq!(
        RealFs.read(&roles.join("s.md"), 100, None).unwrap(),
        b"AWS_KEY"
    );
    // A root given through a symlinked path still matches its real path.
    symlink(&roles, base.join("roles-link")).unwrap();
    let via = base.join("roles-link");
    assert_eq!(
        RealFs.read(&via.join("ok.md"), 100, Some(&via)).unwrap(),
        b"fine"
    );
}

#[test]
fn project_roles_cannot_read_files_outside_through_links() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let state = base.join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(base.join("credentials"), "AWS_KEY").unwrap();
    std::fs::write(
        base.join("elsewhere.toml"),
        "program = [\"sh\"]\ninstructions_text = \"x\"\n",
    )
    .unwrap();
    let repo = base.join("repo");
    let dir = repo.join(".fleet/roles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir(repo.join(".git")).unwrap();
    std::fs::write(
        dir.join("a.toml"),
        "program = [\"sh\"]\ninstructions = \"s.md\"\n",
    )
    .unwrap();
    symlink(base.join("credentials"), dir.join("s.md")).unwrap();
    symlink(base.join("elsewhere.toml"), dir.join("b.toml")).unwrap();
    let dirs: [PathBuf; 0] = [];
    let ctx = Context {
        state_dir: &state,
        lookup_dir: Some(&repo),
        program_dirs: &dirs,
        modules: Ok(&[]),
    };
    let l = list(&RealFs, &ctx);
    let a = l.resolve("a").unwrap();
    assert_eq!(a.instructions, None);
    assert_eq!(
        a.error.as_deref(),
        Some("instructions file \"s.md\": refused: a symlink")
    );
    let b = l.resolve("b").unwrap();
    assert_eq!(
        b.error.as_deref(),
        Some("cannot read the role file: refused: a symlink")
    );
    assert!(!format!("{l:?}").contains("AWS_KEY"));
    // `.fleet/roles` itself linked out of the checkout.
    std::fs::remove_dir_all(repo.join(".fleet")).unwrap();
    let outside = base.join("outside-roles");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("c.toml"), "program = [\"sh\"]\n").unwrap();
    std::fs::create_dir(repo.join(".fleet")).unwrap();
    symlink(&outside, repo.join(".fleet/roles")).unwrap();
    let l = list(&RealFs, &ctx);
    assert_eq!(
        l.resolve("c").unwrap().error.as_deref(),
        Some("cannot read the role file: refused: outside its folder (through a symlink)")
    );
}

#[test]
fn an_unreadable_user_folder_reads_no_project_roles() {
    // The user folder is a file: unknown user roles.
    let fs = repo(FakeFs::new()).file(format!("{STATE}/roles"), "oops");
    let fs = project_file(fs, "overseer", OK);
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &[]));
    assert!(l.roles.is_empty(), "{:?}", l.roles);
    assert_eq!(
        l.errors,
        [
            format!("{STATE}/roles: not a directory"),
            "project roles not read: the user roles folder could not be read".to_owned(),
        ]
    );
    assert!(l.resolve("overseer").is_none());
    // Too many entries: likewise.
    let mut fs = repo(FakeFs::new());
    for i in 0..=MAX_DIR_ENTRIES {
        fs = user_file(fs, &format!("r{i}"), OK);
    }
    let fs = project_file(fs, "overseer", OK);
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &[]));
    assert!(l.resolve("overseer").is_none());
    assert_eq!(l.errors.len(), 2);
    // A missing user folder is just empty.
    let fs = project_file(repo(FakeFs::new()), "overseer", OK);
    let l = list(&fs, &ctx(Some(Path::new(REPO)), &[]));
    assert_eq!(l.resolve("overseer").unwrap().source, Source::Project);
}

#[test]
fn a_broken_role_manages_nothing() {
    let r = load(
        "overseer",
        "program = [\"claude\"]\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\nx = 1\n",
        false,
    );
    assert_eq!(r.error.as_deref(), Some("unknown key \"x\""));
    assert_eq!(r.spec.manages, Manages::Descendants);
    assert_eq!(
        r.to_proto().spec.unwrap().manages,
        fleet_proto::RoleManages::Descendants as i32
    );
    let r = project_error_of("program = [\"c\"]\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n");
    assert_eq!(r, "project roles cannot set manages = \"fleet\"");
    let r = load(
        "p",
        "program = [\"c\"]\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n",
        true,
    );
    assert_eq!(r.spec.manages, Manages::Descendants);
}

#[test]
fn n_in_a_var_value_stays_literal() {
    let v = vars(&[("t", "{n}")]);
    assert_eq!(
        expand_name("job-{t}-{n}", &v, |n| n == "job-{n}-1"),
        "job-{n}-2"
    );
    assert_eq!(expand_name("job-{t}", &v, |_| true), "job-{n}");
    assert_eq!(expand_name("{n}-{n}", &vars(&[]), |n| n == "1-1"), "2-2");
}

#[test]
fn save_never_overwrites_an_existing_md_when_creating() {
    let dir = tempfile::tempdir().unwrap();
    let roles = dir.path().join("roles");
    std::fs::create_dir(&roles).unwrap();
    // `lead.toml` uses `coder.md` as its instructions.
    std::fs::write(roles.join("coder.md"), "lead's text").unwrap();
    assert_eq!(
        save_user_role(dir.path(), &spec("coder"), "new", false),
        Err("coder.md exists (another role's instructions?); not overwritten".into())
    );
    assert_eq!(
        std::fs::read_to_string(roles.join("coder.md")).unwrap(),
        "lead's text"
    );
    assert!(!roles.join("coder.toml").exists());
    assert_eq!(
        std::fs::read_dir(&roles).unwrap().count(),
        1,
        "temp files left"
    );
}

#[test]
fn a_failed_replace_keeps_the_old_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let roles = dir.path().join("roles");
    save_user_role(dir.path(), &spec("r"), "old", false).unwrap();
    // A `.toml` that cannot be renamed over (a non-empty folder).
    std::fs::remove_file(roles.join("r.toml")).unwrap();
    std::fs::create_dir(roles.join("r.toml")).unwrap();
    std::fs::write(roles.join("r.toml/x"), "").unwrap();
    assert!(save_user_role(dir.path(), &spec("r"), "new", true).is_err());
    assert_eq!(std::fs::read_to_string(roles.join("r.md")).unwrap(), "old");
    let mut names: Vec<String> = std::fs::read_dir(&roles)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["r.md", "r.toml"], "temp or backup files left");
}

#[test]
fn replace_refuses_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let roles = dir.path().join("roles");
    std::fs::create_dir(&roles).unwrap();
    std::fs::write(dir.path().join("target.toml"), "program = [\"x\"]\n").unwrap();
    symlink(dir.path().join("target.toml"), roles.join("r.toml")).unwrap();
    assert_eq!(
        save_user_role(dir.path(), &spec("r"), "", true),
        Err("r.toml is a symlink; not replaced".into())
    );
    std::fs::remove_file(roles.join("r.toml")).unwrap();
    symlink(dir.path().join("target.toml"), roles.join("r.md")).unwrap();
    assert_eq!(
        save_user_role(dir.path(), &spec("r"), "text", true),
        Err("r.md is a symlink; not replaced".into())
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("target.toml")).unwrap(),
        "program = [\"x\"]\n"
    );
}

#[test]
fn concurrent_creates_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                let mut s = spec("race");
                s.description = format!("writer {i}");
                save_user_role(&path, &s, &format!("text {i}"), false)
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    // The winner's two files belong together.
    let toml = std::fs::read_to_string(path.join("roles/race.toml")).unwrap();
    let md = std::fs::read_to_string(path.join("roles/race.md")).unwrap();
    let i = md.strip_prefix("text ").unwrap();
    assert!(toml.contains(&format!("writer {i}")), "{toml} / {md}");
}

// Module roles (ADR 0186).

const MODS: &str = "/home/u/.fleet/modules";

/// Enabled module `name`, whose manifest lists `roles` and whose verified
/// folder holds `files` (paths in it).
fn module(name: &str, roles: &[&str], files: &[(&str, &str)]) -> ModuleRoles {
    let dir = PathBuf::from(MODS).join(name);
    let mut fs = FakeFs::new();
    for (rel, text) in files {
        fs = fs.file(dir.join(rel), text);
    }
    ModuleRoles {
        module: name.into(),
        dir,
        files: Ok(ModuleFiles {
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            fs,
        }),
    }
}

fn broken_module(name: &str, why: &str) -> ModuleRoles {
    ModuleRoles {
        module: name.into(),
        dir: PathBuf::from(MODS).join(name),
        files: Err(why.into()),
    }
}

fn list_with(fs: &FakeFs, modules: &[ModuleRoles], dirs: &[PathBuf]) -> Listing {
    let mut c = ctx(Some(Path::new(REPO)), dirs);
    c.modules = Ok(modules);
    list(fs, &c)
}

fn of<'a>(l: &'a Listing, name: &str) -> Vec<(Source, Option<&'a str>, Option<Source>)> {
    l.roles
        .iter()
        .filter(|r| r.name == name)
        .map(|r| (r.source, r.module.as_deref(), r.shadowed_by))
        .collect()
}

#[test]
fn a_module_role_loads_and_names_its_module() {
    let k8s = module(
        "k8s",
        &["./roles/sre.toml"],
        &[
            (
                "roles/sre.toml",
                "program = [\"claude\"]\ninstructions = \"sre.md\"\ncwd = \"~/ops\"\n",
            ),
            ("roles/sre.md", "Watch the cluster."),
        ],
    );
    let l = list_with(&FakeFs::new(), &[k8s], &[]);
    let r = l.resolve("sre").expect("listed");
    assert_eq!(r.error, None);
    assert_eq!(r.source, Source::Module);
    assert_eq!(r.module.as_deref(), Some("k8s"));
    assert_eq!(r.instructions.as_deref(), Some("Watch the cluster."));
    assert_eq!(
        r.path.as_deref(),
        Some(Path::new("/home/u/.fleet/modules/k8s/roles/sre.toml"))
    );
    assert!(r.source.is_user_side(), "the user installed the module");
    let info = r.to_proto();
    assert_eq!(info.source(), RoleSource::RoleModule);
    assert_eq!(info.module, "k8s");
}

#[test]
fn a_module_role_is_shadowed_by_the_users_and_shadows_built_in_and_project() {
    let files: &[(&str, &str)] = &[("claude.toml", OK), ("mine.toml", OK), ("pre.toml", OK)];
    let m = module("set", &["claude.toml", "mine.toml", "pre.toml"], files);
    let fs = user_file(project_file(repo(FakeFs::new()), "claude", OK), "mine", OK).file(
        format!("{STATE}/config.toml"),
        "[[gui.presets]]\nname = \"pre\"\ncommand = [\"x\"]\n",
    );
    let l = list_with(&fs, std::slice::from_ref(&m), &[]);
    assert_eq!(l.resolve("mine").unwrap().source, Source::User);
    assert!(of(&l, "mine").contains(&(Source::Module, Some("set"), Some(Source::User))));
    assert_eq!(l.resolve("pre").unwrap().source, Source::Preset);
    assert!(of(&l, "pre").contains(&(Source::Module, Some("set"), Some(Source::Preset))));
    assert_eq!(l.resolve("claude").unwrap().source, Source::Module);
    assert!(of(&l, "claude").contains(&(Source::Project, None, Some(Source::Module))));

    // Without presets the built-ins are on: the module's "claude" wins.
    let fs = project_file(repo(FakeFs::new()), "claude", OK).file("/bin/claude", "");
    let dirs = [PathBuf::from("/bin")];
    let l = list_with(&fs, std::slice::from_ref(&m), &dirs);
    assert_eq!(l.resolve("claude").unwrap().source, Source::Module);
    assert!(of(&l, "claude").contains(&(Source::Builtin, None, Some(Source::Module))));

    // No module (disabled): its roles are gone, the others take the names.
    let l = list_with(&fs, &[], &dirs);
    assert_eq!(l.resolve("claude").unwrap().source, Source::Builtin);
    assert_eq!(l.resolve("mine"), None);
    assert!(l.roles.iter().all(|r| r.source != Source::Module));
}

#[test]
fn two_modules_with_one_role_name_the_first_by_name_wins() {
    let a = module("a", &["sre.toml"], &[("sre.toml", OK)]);
    let b = module("b", &["sre.toml"], &[("sre.toml", OK)]);
    let l = list_with(&FakeFs::new(), &[a, b], &[]);
    assert_eq!(l.resolve("sre").unwrap().module.as_deref(), Some("a"));
    assert!(of(&l, "sre").contains(&(Source::Module, Some("b"), Some(Source::Module))));
}

#[test]
fn a_module_role_may_manage_its_project_but_never_the_fleet() {
    let lead = "program = [\"claude\"]\nmanages = \"project\"\nspawnable_by = [\"user\"]\n";
    let m = module(
        "m",
        &[
            "boss.toml",
            "lead.toml",
            "anyone.toml",
            "rel.toml",
            "notes.md",
        ],
        &[
            (
                "boss.toml",
                "program = [\"claude\"]\nmanages = \"fleet\"\nspawnable_by = [\"user\"]\n",
            ),
            ("lead.toml", lead),
            (
                "anyone.toml",
                "program = [\"claude\"]\nmanages = \"project\"\n",
            ),
            ("rel.toml", "program = [\"claude\"]\ncwd = \"src\"\n"),
            ("notes.md", OK),
        ],
    );
    let l = list_with(&FakeFs::new(), &[m], &[]);
    let err = |n: &str| l.resolve(n).unwrap().error.clone().unwrap_or_default();
    // ADR 0186: the user's answer.
    assert_eq!(err("lead"), "");
    assert_eq!(l.resolve("lead").unwrap().spec.manages, Manages::Project);
    assert_eq!(err("boss"), "module roles cannot set manages = \"fleet\"");
    assert_eq!(
        l.resolve("boss").unwrap().spec.manages,
        Manages::Descendants
    );
    assert_eq!(
        err("anyone"),
        "manages = \"project\" needs a user role whose spawnable_by is not \"any\""
    );
    assert_eq!(err("rel"), "cwd \"src\" must be absolute or start with ~/");
    assert_eq!(err("notes.md"), "a role file's name must end in .toml");
}

#[test]
fn an_agent_of_a_module_role_counts_for_a_user_roles_spawnable_by() {
    let only = SpawnableBy::Only(vec!["lead".into()]);
    let lead = Caller::Agent(Some(("lead", Source::Module)));
    assert_eq!(may_spawn("w", Source::User, &only, lead), Ok(()));
    assert_eq!(may_spawn("w", Source::Module, &only, lead), Ok(()));
    let project = Caller::Agent(Some(("lead", Source::Project)));
    assert!(may_spawn("w", Source::Module, &only, project).is_err());
}

#[test]
fn a_module_that_cannot_be_loaded_is_reported_and_project_roles_are_not_read() {
    // Its names are unknown: a repository must not take one of them.
    let fs = project_file(repo(FakeFs::new()), "sre", OK);
    let bad = broken_module("k8s", "module k8s: its files changed");
    let good = module("ok", &["fine.toml"], &[("fine.toml", OK)]);
    let l = list_with(&fs, &[bad, good], &[]);
    assert_eq!(l.resolve("sre"), None);
    assert_eq!(l.resolve("fine").unwrap().source, Source::Module);
    assert_eq!(
        l.errors,
        [
            "module k8s: its files changed",
            "project roles not read: a module's roles could not be read"
        ]
    );
    assert!(l.checkout.is_some());

    // The records themselves unreadable: the same.
    let mut c = ctx(Some(Path::new(REPO)), &[]);
    c.modules = Err("cannot read the installed modules: boom");
    let l = list(&fs, &c);
    assert_eq!(l.resolve("sre"), None);
    assert_eq!(l.errors[0], "cannot read the installed modules: boom");
}
