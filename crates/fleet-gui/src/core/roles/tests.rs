use super::*;

fn spec(name: &str, program: &[&str]) -> RoleSpec {
    RoleSpec {
        name: name.into(),
        program: program.iter().map(|w| (*w).to_owned()).collect(),
        spawnable_by: vec!["any".into()],
        ..Default::default()
    }
}

fn info(name: &str, source: RoleSource) -> RoleInfo {
    RoleInfo {
        spec: Some(spec(name, &["claude"])),
        source: source as i32,
        path: format!("/r/{name}.toml"),
        ..Default::default()
    }
}

/// A `RoleList` as the daemon sends it: by source, then name.
fn fixture() -> RoleList {
    let mut overseer = info("overseer", RoleSource::RoleUser);
    {
        let s = overseer.spec.as_mut().unwrap();
        s.manages = RoleManages::Fleet as i32;
        s.spawnable_by = vec!["user".into()];
        s.has_instructions = true;
        s.cwd = "/Users/me/src/fleetd".into();
        s.description = "Oversees the fleet".into();
    }
    let mut broken = info("broken", RoleSource::RoleUser);
    broken.error = "unknown key \"supervise\"".into();
    let mut coder = info("coder", RoleSource::RoleProject);
    coder.spec.as_mut().unwrap().vars = vec!["issue".into(), "area".into()];
    let mut shadowed = info("overseer", RoleSource::RoleProject);
    shadowed.shadowed_by = RoleSource::RoleUser as i32;
    let mut claude = info("claude", RoleSource::RoleBuiltin);
    claude.spec.as_mut().unwrap().title = "Claude".into();
    claude.path.clear();
    let mut review = info("review", RoleSource::RolePreset);
    review.spec.as_mut().unwrap().title = "Review".into();
    review.path.clear();
    RoleList {
        roles: vec![overseer, broken, coder, shadowed, claude, review],
        checkout: "/Users/me/src/fleetd".into(),
        presets_in_use: true,
        errors: vec![],
    }
}

fn home() -> &'static Path {
    Path::new("/Users/me")
}

#[test]
fn the_list_model_groups_and_filters_the_usable_roles() {
    let roles = Roles::from_list(fixture());
    let names: Vec<&str> = roles.usable().iter().map(|r| r.name()).collect();
    // No load error, nothing shadowing: in the daemon's order.
    assert_eq!(names, ["overseer", "coder", "claude", "review"]);
    assert_eq!(roles.get("broken"), None);
    assert_eq!(roles.get("coder").unwrap().source, RoleSource::RoleProject);
    // `get` never returns the shadowed project overseer.
    assert_eq!(roles.get("overseer").unwrap().source, RoleSource::RoleUser);
    let groups: Vec<(Group, usize)> = roles
        .groups()
        .into_iter()
        .map(|(g, rows)| (g, rows.len()))
        .collect();
    assert_eq!(
        groups,
        [
            (Group::User, 2),
            (Group::Project, 2),
            (Group::Builtin, 1),
            (Group::Preset, 1)
        ]
    );
    assert_eq!(roles.error_count(), 1);
    assert_eq!(
        roles.errors_note().as_deref(),
        Some("1 role has errors · Settings")
    );
    assert!(!roles.fallback);
    assert_eq!(Roles::default().errors_note(), None);
}

#[test]
fn a_module_role_is_grouped_under_modules_and_names_its_module() {
    let mut sre = info("sre", RoleSource::RoleModule);
    sre.module = "k8s".into();
    let list = RoleList {
        roles: vec![sre, info("coder", RoleSource::RoleUser)],
        ..Default::default()
    };
    let roles = Roles::from_list(list);
    let groups: Vec<&str> = roles.groups().iter().map(|(g, _)| g.title()).collect();
    assert_eq!(groups, ["User", "Modules"]);
    assert_eq!(roles.get("sre").unwrap().tooltip(), "module k8s role");
}

#[test]
fn titles_summaries_and_badges() {
    let roles = Roles::from_list(fixture());
    let overseer = roles.get("overseer").unwrap();
    assert_eq!(overseer.title(), "overseer");
    assert_eq!(
        overseer.summary(home()),
        "claude · instructions · ~/src/fleetd"
    );
    assert!(overseer.manages_fleet());
    assert_eq!(overseer.spawnable_text(), "user");
    assert_eq!(overseer.tooltip(), "Oversees the fleet (user role)");
    let claude = roles.get("claude").unwrap();
    assert_eq!(claude.title(), "Claude");
    assert_eq!(claude.chooser_title(), "Claude");
    assert!(!claude.manages_fleet());
    assert_eq!(claude.tooltip(), "built-in role");
    let coder = roles.get("coder").unwrap();
    assert_eq!(coder.chooser_title(), "coder…");
    let broken = &roles.roles[1];
    assert!(!broken.usable());
    assert!(broken.error.as_deref().unwrap().contains("supervise"));
    assert_eq!(roles.roles[3].shadowed_by, Some(RoleSource::RoleUser));
}

#[test]
fn a_role_with_vars_needs_every_value_before_it_spawns() {
    let roles = Roles::from_list(fixture());
    let coder = roles.get("coder").unwrap().clone();
    let given = BTreeMap::from([("area".to_owned(), "gui".to_owned())]);
    let mut sel = RoleSelection::new(coder, &given);
    assert_eq!(sel.values, ["", "gui"]);
    assert!(!sel.complete());
    assert_eq!(sel.missing(), Some("issue"));
    let fields = || RoleSheetFields {
        dir: " ",
        lookup_dir: "/w/fleetd",
        name: "",
        labels: HashMap::from([
            ("team".to_owned(), "x".to_owned()),
            ("fleet.role".to_owned(), "nope".to_owned()),
        ]),
        prompt: " fix it ",
        worktree: None,
    };
    assert_eq!(sheet_request(&sel, fields()).unwrap_err(), "fill in issue");
    sel.values[0] = " 212 ".into();
    assert!(sel.complete());
    let req = sheet_request(&sel, fields()).unwrap();
    assert_eq!(req.role, "coder");
    assert_eq!(req.vars["issue"], "212");
    assert_eq!(req.vars["area"], "gui");
    // A blank folder: the role's cwd, else the lookup dir (the daemon's
    // choice); project roles are looked up from the recent folder.
    assert_eq!(req.cwd, "");
    assert_eq!(req.from_dir, "/w/fleetd");
    assert_eq!(req.name, "");
    assert_eq!(req.prompt, "fix it");
    assert!(req.attach);
    // Read-only labels never go out.
    assert_eq!(
        req.labels,
        HashMap::from([("team".to_owned(), "x".to_owned())])
    );
    assert!(!req.new_worktree);
    let req = sheet_request(
        &sel,
        RoleSheetFields {
            dir: "/w/other",
            name: "c-1",
            worktree: Some(("fleet/c".into(), "main".into())),
            ..fields()
        },
    )
    .unwrap();
    assert_eq!(
        (req.cwd.as_str(), req.from_dir.as_str()),
        ("/w/other", "/w/other")
    );
    assert_eq!(req.name, "c-1");
    assert!(req.new_worktree);
    assert_eq!(req.worktree_branch, "fleet/c");
    assert_eq!(req.worktree_base, "main");
}

#[test]
fn the_chooser_starts_a_role_without_vars_and_opens_the_sheet_for_one_with() {
    let roles = Roles::from_list(fixture());
    match chooser_start(roles.get("claude").unwrap(), "/w/fleetd", &[]) {
        Some(ChooserStart::Spawn(req)) => {
            assert_eq!(req.role, "claude");
            assert_eq!(req.cwd, "/w/fleetd");
            assert_eq!(req.from_dir, "/w/fleetd");
            assert!(req.vars.is_empty());
            assert!(req.attach);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        chooser_start(roles.get("coder").unwrap(), "/w/fleetd", &[]),
        Some(ChooserStart::Sheet(RolePrefill {
            name: "coder".into(),
            focus_var: true,
            ..Default::default()
        }))
    );
}

#[test]
fn an_old_daemon_falls_back_to_the_local_presets_as_plain_spawns() {
    let presets = usable(&[
        Preset::new("Claude (continue)", &["claude", "--continue"]),
        Preset::new("omp", &["omp"]),
    ]);
    let roles = Roles::fallback(&presets);
    assert!(roles.fallback);
    let names: Vec<(&str, &str)> = roles
        .usable()
        .iter()
        .map(|r| (r.name(), r.title()))
        .collect();
    assert_eq!(
        names,
        [("claude-continue", "Claude (continue)"), ("omp", "omp")]
    );
    let r = roles.get("claude-continue").unwrap();
    assert!(r.local);
    assert_eq!(r.command_line(), "claude --continue");
    match chooser_start(r, "/w", &[]) {
        Some(ChooserStart::Plain(req)) => {
            assert_eq!(req.program, "claude");
            assert_eq!(req.args, ["--continue"]);
            assert_eq!(req.cwd, "/w");
            assert!(req.labels.contains_key(NAME_LABEL));
        }
        other => panic!("{other:?}"),
    }
    // Edit as command (and a preset's click) fills the fields.
    let p = Prefill::command_of(r);
    assert_eq!(p.command.as_deref(), Some("claude --continue"));
    assert_eq!(p.role, None);
}

#[test]
fn slugs_match_the_daemons() {
    assert_eq!(
        slug("Claude (continue)").as_deref(),
        Some("claude-continue")
    );
    assert_eq!(slug("  Review!  ").as_deref(), Some("review"));
    assert_eq!(slug("()"), None);
}

#[test]
fn role_names_are_checked_as_the_daemon_checks_them() {
    assert!(check_role_name("coder").is_ok());
    assert!(check_role_name("a.b_c-1").is_ok());
    assert!(check_role_name("-x").is_err());
    assert!(check_role_name("").is_err());
    assert!(check_role_name("a b").is_err());
    assert!(check_role_name(&"x".repeat(65)).is_err());
    assert_eq!(check_role_name("user").unwrap_err(), "\"user\" is reserved");
    assert!(check_role_name("any").is_err());
}

fn agent(name: Option<&str>, program: &str, args: &[&str]) -> AgentInfo {
    let mut info = AgentInfo {
        program: program.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: "/w/fleetd".into(),
        ..Default::default()
    };
    if let Some(n) = name {
        info.labels.insert(NAME_LABEL.into(), n.into());
    }
    info
}

#[test]
fn save_as_role_names_the_role_after_the_agent() {
    assert_eq!(
        role_name_for(&agent(Some("build-otter"), "claude", &[])),
        "build"
    );
    // Not an animal: the whole name.
    assert_eq!(
        role_name_for(&agent(Some("build-fix"), "claude", &[])),
        "build-fix"
    );
    assert_eq!(
        role_name_for(&agent(Some("my agent!"), "claude", &[])),
        "my-agent"
    );
    assert_eq!(
        role_name_for(&agent(Some("user"), "claude", &[])),
        "user-role"
    );
    // No name: the task word.
    let word = task_word("claude", &["fix the SIGTERM race".into()], "/w/fleetd");
    assert_eq!(
        role_name_for(&agent(None, "claude", &["fix the SIGTERM race"])),
        word
    );
}

#[test]
fn save_as_role_from_a_running_agent() {
    let mut info = agent(Some("lint-heron"), "claude", &["--model", "opus 4", "go"]);
    info.labels.insert("team".into(), "gui".into());
    info.labels.insert("fleet.parent".into(), "3".into());
    let d = SaveDraft::from_agent(&info);
    assert_eq!(d.name, "lint");
    assert_eq!(d.command, "claude --model 'opus 4' go");
    // Which argument was the prompt is not guessed.
    assert_eq!(d.instructions, "");
    assert_eq!(d.folder, "/w/fleetd");
    assert!(!d.use_folder);
    assert_eq!(d.labels, "team=gui");
    let req = d.request(false).unwrap();
    let s = req.spec.unwrap();
    assert_eq!(s.name, "lint");
    assert_eq!(s.program, ["claude", "--model", "opus 4", "go"]);
    assert_eq!(s.cwd, "");
    assert!(!s.has_instructions);
    assert_eq!(s.labels["team"], "gui");
    assert!(!req.replace);
    assert_eq!(req.instructions, "");
}

#[test]
fn save_as_role_from_the_sheet_and_its_checks() {
    let d = SaveDraft::from_sheet(
        "claude --continue",
        " Review the PR.\nNever push. ",
        "/w/fleetd",
        "team=gui",
        "review-heron",
    );
    assert_eq!(d.name, "review");
    assert_eq!(d.instructions, "Review the PR.\nNever push.");
    let mut d2 = d.clone();
    d2.use_folder = true;
    let req = d2.request(true).unwrap();
    assert!(req.replace);
    let s = req.spec.unwrap();
    assert_eq!(s.cwd, "/w/fleetd");
    assert!(s.has_instructions);
    assert_eq!(req.instructions, "Review the PR.\nNever push.");
    let bad = |f: &dyn Fn(&mut SaveDraft)| {
        let mut d = d.clone();
        f(&mut d);
        d.request(false).unwrap_err()
    };
    assert!(bad(&|d| d.name = "any".into()).contains("reserved"));
    assert_eq!(bad(&|d| d.command = " ".into()), "enter a command");
    assert!(bad(&|d| d.command = "'open".into()).starts_with("cannot parse"));
    assert!(bad(&|d| d.labels = "nokey".into()).len() > 3);
    assert!(is_exists_error("role \"review\" exists"));
    assert!(!is_exists_error("roles folder exists but is a file"));
}

fn snapshot() -> RoleSnapshot {
    let mut s = spec("coder", &["claude"]);
    s.vars = vec!["issue".into()];
    s.name_pattern = "coder-{issue}".into();
    s.description = "Codes".into();
    s.cwd = "~/src".into();
    s.labels.insert("project".into(), "fleetd".into());
    s.env.insert("RUST_LOG".into(), "info".into());
    s.worktree = true;
    s.spawnable_by = vec!["user".into(), "overseer".into()];
    RoleSnapshot {
        role: Some(RoleInfo {
            spec: Some(s),
            source: RoleSource::RoleProject as i32,
            ..Default::default()
        }),
        instructions: "Fix issue 212.".into(),
        vars: HashMap::from([("issue".to_owned(), "212".to_owned())]),
        prompt: "start with the tests".into(),
        extra_labels: HashMap::from([("team".to_owned(), "gui".to_owned())]),
        explicit_cwd: String::new(),
        spawned_unix_ms: 1,
        model: String::new(),
    }
}

#[test]
fn save_as_role_from_a_snapshot_is_a_copy() {
    let d = SaveDraft::from_snapshot(&snapshot(), "/w/fleetd");
    assert_eq!(d.name, "coder-copy");
    assert_eq!(d.description, "Codes");
    assert_eq!(d.command, "claude");
    assert_eq!(d.instructions, "Fix issue 212.");
    assert_eq!(d.folder, "~/src");
    assert!(d.use_folder);
    assert_eq!(d.labels, "project=fleetd, team=gui");
    let s = d.request(false).unwrap().spec.unwrap();
    // The instructions are substituted: no vars, no pattern.
    assert!(s.vars.is_empty());
    assert_eq!(s.name_pattern, "");
    // What the sheet does not show is kept.
    assert_eq!(s.env["RUST_LOG"], "info");
    assert!(s.worktree);
    assert_eq!(s.spawnable_by, ["user", "overseer"]);
    assert_eq!(s.cwd, "~/src");
}

#[test]
fn a_project_roles_relative_folder_is_made_absolute_for_a_user_copy() {
    let mut snap = snapshot();
    {
        let info = snap.role.as_mut().unwrap();
        info.path = "/w/fleetd/.fleet/roles/coder.toml".into();
        info.spec.as_mut().unwrap().cwd = "crates/fleet-gui".into();
    }
    let d = SaveDraft::from_snapshot(&snap, "/w/fleetd/crates");
    assert_eq!(d.folder, "/w/fleetd/crates/fleet-gui");
    assert!(d.use_folder);
    assert_eq!(
        d.request(false).unwrap().spec.unwrap().cwd,
        "/w/fleetd/crates/fleet-gui"
    );
    // No file to tell the checkout by: the agent's folder, unticked.
    snap.role.as_mut().unwrap().path.clear();
    let d = SaveDraft::from_snapshot(&snap, "/w/fleetd/crates");
    assert_eq!(d.folder, "/w/fleetd/crates");
    assert!(!d.use_folder);
    assert_eq!(d.request(false).unwrap().spec.unwrap().cwd, "");
    // An explicit folder wins.
    snap.explicit_cwd = "/elsewhere".into();
    let d = SaveDraft::from_snapshot(&snap, "/w");
    assert_eq!((d.folder.as_str(), d.use_folder), ("/elsewhere", true));
}

fn with_models(models: &[&str]) -> Role {
    let mut s = spec("coder", &["claude"]);
    s.models = models.iter().map(|m| (*m).to_owned()).collect();
    Role {
        spec: s,
        source: RoleSource::RoleUser,
        ..Default::default()
    }
}

#[test]
fn a_roles_model_is_the_asked_one_else_its_first() {
    let sent = |sel: &RoleSelection| {
        sheet_request(sel, RoleSheetFields::default())
            .unwrap()
            .model
    };
    let mut sel = RoleSelection::new(with_models(&["opus", "sonnet"]), &BTreeMap::new());
    assert_eq!(sel.model(), "opus");
    assert_eq!(sent(&sel), "opus");
    assert_eq!(sel.model_note(), None);
    sel.asked_model = "sonnet".into();
    assert_eq!(sel.model(), "sonnet");
    assert_eq!(sent(&sel), "sonnet");
    assert_eq!(sel.model_note(), None);
    // No longer listed: the default, and a note.
    sel.asked_model = "haiku".into();
    assert_eq!(sent(&sel), "opus");
    assert_eq!(
        sel.model_note().as_deref(),
        Some("haiku is no longer in role \"coder\"'s models; opus is selected")
    );
    // No models at all: none is sent.
    sel.role = with_models(&[]);
    assert_eq!(sel.model(), "");
    assert_eq!(sent(&sel), "");
    assert_eq!(
        sel.model_note().as_deref(),
        Some("role \"coder\" no longer offers model haiku (it lists no models)")
    );
    sel.asked_model.clear();
    assert_eq!(sel.model_note(), None);
}

#[test]
fn save_as_role_offers_the_bases_models_to_edit_or_clear() {
    let mut snap = snapshot();
    snap.role.as_mut().unwrap().spec.as_mut().unwrap().models =
        vec!["opus".into(), "sonnet".into()];
    let mut d = SaveDraft::from_snapshot(&snap, "/w");
    assert_eq!(d.models, "opus, sonnet");
    assert!(d.has_models());
    let models = |d: &SaveDraft| d.request(false).unwrap().spec.unwrap().models;
    assert_eq!(models(&d), ["opus", "sonnet"]);
    d.models = " sonnet,haiku , ".into();
    assert_eq!(models(&d), ["sonnet", "haiku"]);
    // A program without a model flag: cleared, the role saves.
    d.command = "sh".into();
    d.models.clear();
    assert!(models(&d).is_empty());
    // The field stays, so it can be typed again.
    assert!(d.has_models());
    assert!(!SaveDraft::from_snapshot(&snapshot(), "/w").has_models());
}

#[test]
fn duplicate_of_a_role_agent_selects_the_role_with_its_snapshot() {
    let mut info = agent(
        Some("coder-212"),
        "claude",
        &["--append-system-prompt", "x"],
    );
    info.labels.insert(ROLE_LABEL.into(), "coder".into());
    assert_eq!(role_of(&info), Some("coder"));
    let p = Prefill::duplicate_role(&info, &snapshot());
    let r = p.role.clone().unwrap();
    assert_eq!(r.name, "coder");
    assert_eq!(r.vars["issue"], "212");
    assert_eq!(r.prompt, "start with the tests");
    assert_eq!(r.labels, "team=gui");
    assert!(!r.focus_var);
    assert_eq!(r.model, "");
    let sonnet = RoleSnapshot {
        model: "sonnet".into(),
        ..snapshot()
    };
    let dup = Prefill::duplicate_role(&info, &sonnet);
    assert_eq!(dup.role.unwrap().model, "sonnet");
    // The command prefill stays, for when the role no longer resolves.
    assert_eq!(
        p.command.as_deref(),
        Some("claude --append-system-prompt x")
    );
    assert_eq!(p.dir.as_deref(), Some("/w/fleetd"));
    assert!(Prefill::note("coder").contains("\"coder\""));
    assert_eq!(role_of(&agent(None, "sh", &[])), None);
}

#[test]
fn defaults_are_the_candidates_found() {
    let names = |found: &dyn Fn(&str) -> bool| -> Vec<String> {
        default_presets(found).into_iter().map(|p| p.name).collect()
    };
    assert_eq!(
        names(&|p| p == "claude" || p == "omp"),
        ["Claude", "Claude (continue)", "omp"]
    );
    assert!(names(&|_| false).is_empty());
    let all = default_presets(|_| true);
    assert_eq!(all.len(), 4);
    assert_eq!(all[1].command, ["claude", "--continue"]);
}

#[test]
fn detection_looks_in_path_then_the_usual_folders() {
    let home = tempfile::tempdir().unwrap();
    let on_path = tempfile::tempdir().unwrap();
    std::fs::write(on_path.path().join("codex"), "").unwrap();
    std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    std::fs::write(home.path().join(".local/bin/claude"), "").unwrap();
    let path = std::env::join_paths([on_path.path()]).unwrap();
    let found: Vec<String> = detect_presets(&Target::Local, &path, home.path())
        .into_iter()
        .map(|p| p.name)
        .filter(|n| n != "omp")
        .collect();
    assert_eq!(found, ["Claude", "Claude (continue)", "Codex"]);
    // A remote PATH is not seen: every candidate.
    let remote = Target::Ssh { dest: "box".into() };
    assert_eq!(
        detect_presets(&remote, OsStr::new(""), home.path()).len(),
        4
    );
    // PATH comes first, the extras once.
    let dirs = search_dirs(&path, home.path());
    assert_eq!(dirs[0], on_path.path());
    let path2 = std::env::join_paths([home.path().join(".local/bin")]).unwrap();
    let dirs2 = search_dirs(&path2, home.path());
    assert_eq!(
        dirs2
            .iter()
            .filter(|d| **d == home.path().join(".local/bin"))
            .count(),
        1
    );
}

#[test]
fn config_presets_parse_and_unusable_ones_are_dropped() {
    #[derive(Deserialize)]
    struct F {
        presets: Vec<Preset>,
    }
    let f: F = toml::from_str(
        r#"
        [[presets]]
        name = "Review"
        command = ["claude", "--model", "opus"]
        labels = { role = "reviewer", name = "x", "fleet.depth" = "1" }
        [[presets]]
        name = " "
        command = ["sh"]
        [[presets]]
        name = "Empty"
        command = []
        [[presets]]
        name = "Review"
        command = ["other"]
        "#,
    )
    .unwrap();
    let got = usable(&f.presets);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].command_line(), "claude --model opus");
    assert_eq!(got[0].labels_text(), "role=reviewer");
}

#[test]
fn the_prompt_is_the_last_argument_and_names_the_agent() {
    let mut args = vec!["--continue".to_owned()];
    append_prompt(&mut args, "   ");
    assert_eq!(args, ["--continue"]);
    append_prompt(&mut args, "  fix the \"LTO\" build ");
    assert_eq!(args, ["--continue", "fix the \"LTO\" build"]);
    assert_eq!(name_source("claude", ""), "claude");
    let line = name_source("claude", "fix the SIGTERM race");
    assert_eq!(
        shell_words::split(&line).unwrap(),
        ["claude", "fix the SIGTERM race"]
    );
}

#[test]
fn duplicate_keeps_command_folder_and_labels_but_not_the_name() {
    let mut info = AgentInfo {
        program: "claude".into(),
        args: vec!["--continue".into(), "fix the build".into()],
        cwd: "/w/fleetd".into(),
        ..Default::default()
    };
    info.labels.insert("name".into(), "build-otter".into());
    info.labels.insert("role".into(), "fixer".into());
    info.labels.insert("fleet.parent".into(), "3".into());
    info.labels.insert("kind".into(), "x".into());
    let p = Prefill::duplicate(&info);
    assert_eq!(
        p.command.as_deref(),
        Some("claude --continue 'fix the build'")
    );
    assert_eq!(p.dir.as_deref(), Some("/w/fleetd"));
    assert_eq!(p.labels, "kind=x, role=fixer");
    let words = shell_words::split(p.command.as_deref().unwrap()).unwrap();
    assert_eq!(words[2], "fix the build");
}

#[test]
fn a_preset_request_is_named_and_unique() {
    let mut p = Preset::new("omp", &["omp"]);
    p.labels.insert("role".into(), "worker".into());
    let a = preset_request(&p, "/w/fleetd".into(), &[]).unwrap();
    assert_eq!(a.program, "omp");
    assert_eq!(a.labels["role"], "worker");
    let name = a.labels[NAME_LABEL].clone();
    let b = preset_request(&p, "/w/fleetd".into(), &[name.as_str()]).unwrap();
    assert_ne!(b.labels[NAME_LABEL], name);
    assert!(preset_request(&Preset::new("x", &[]), "/".into(), &[]).is_none());
}
