// Roles in the workspace (ADR 0135): the sheet sends `SpawnRole`, the
// split chooser starts a role or opens the sheet, the palette lists roles
// by name, Duplicate and Save as role read the snapshot, and nothing asks
// for roles at launch.

use super::*;
use crate::core::menus::RowMenuItem;
use fleet_proto::{RoleInfo, RoleList, RoleManages, RoleSnapshot, RoleSource, RoleSpec};

fn info(name: &str, source: RoleSource, vars: &[&str]) -> RoleInfo {
    RoleInfo {
        spec: Some(RoleSpec {
            name: name.into(),
            program: vec!["claude".into()],
            vars: vars.iter().map(|v| (*v).to_owned()).collect(),
            spawnable_by: vec!["any".into()],
            ..Default::default()
        }),
        source: source as i32,
        ..Default::default()
    }
}

/// A user overseer, a project coder with a var, a broken user role and
/// the built-in Claude.
fn fixture() -> RoleList {
    let mut overseer = info("overseer", RoleSource::RoleUser, &[]);
    overseer.spec.as_mut().unwrap().manages = RoleManages::Fleet as i32;
    let mut broken = info("broken", RoleSource::RoleUser, &[]);
    broken.error = "unknown key \"supervise\"".into();
    let coder = info("coder", RoleSource::RoleProject, &["issue"]);
    let mut claude = info("claude", RoleSource::RoleBuiltin, &[]);
    claude.spec.as_mut().unwrap().title = "Claude".into();
    RoleList {
        roles: vec![overseer, broken, coder, claude],
        checkout: "/w/fleetd".into(),
        ..Default::default()
    }
}

fn with_roles(fake: &Fake) {
    *fake.roles.lock().unwrap() = Some(fixture());
}

fn selected_role(s: &mut Setup<'_>) -> Option<String> {
    let sheet = s.ws.read_with(s.cx, |w, _| w.sheet().cloned()).unwrap();
    sheet.read_with(s.cx, |sh, _| {
        sh.selected_role().map(|r| r.name().to_owned())
    })
}

fn var_field(s: &mut Setup<'_>, i: usize) -> Entity<TextField> {
    let sheet = s.ws.read_with(s.cx, |w, _| w.sheet().cloned()).unwrap();
    sheet.read_with(s.cx, |sh, _| sh.role.as_ref().unwrap().vars[i].clone())
}

#[gpui::test]
fn roles_are_not_listed_at_launch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(7, "/w/fleetd", 1)]);
    assert!(role_lists(&fake).is_empty(), "the cold-start gate");
    assert!(!s.app.read_with(s.cx, |a, _| a.roles_seq() > 0));
    // The first use asks, from the sheet's folder.
    s.cx.simulate_keystrokes("cmd-n");
    s.cx.run_until_parked();
    assert_eq!(role_lists(&fake), ["/w/fleetd"]);
    assert!(s.app.read_with(s.cx, |a, _| a.roles_seq() > 0));
}

#[gpui::test]
fn the_sheet_selects_a_role_and_sends_spawn_role(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr");
    s.cx.run_until_parked();
    // Buttons: the usable roles (not the broken one), with a note.
    assert!(drawn(&mut s, "role-errors"));
    let titles = s.ws.read_with(s.cx, |w, cx| {
        w.sheet()
            .unwrap()
            .read(cx)
            .roles
            .usable()
            .iter()
            .map(|r| r.title().to_owned())
            .collect::<Vec<_>>()
    });
    assert_eq!(titles, ["overseer", "coder", "Claude"]);
    click(&mut s, "role-1");
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert!(drawn(&mut s, "role-summary"));
    // Spawn waits for the var.
    let can = |s: &mut Setup<'_>| {
        s.ws.read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).can_spawn())
    };
    assert!(!can(&mut s));
    s.cx.simulate_keystrokes("enter");
    assert!(role_spawns(&fake).is_empty());
    // The caret is in the var field: typing fills it.
    s.cx.simulate_input("212");
    assert_eq!(
        var_field(&mut s, 0).read_with(s.cx, |f, _| f.text().to_owned()),
        "212"
    );
    assert!(can(&mut s));
    set_sheet_text(&mut s, |sh| sh.prompt.clone(), "start with the tests");
    s.cx.simulate_keystrokes("enter");
    let spawns = role_spawns(&fake);
    assert_eq!(spawns.len(), 1, "{:?}", fake.calls());
    let req = &spawns[0];
    assert_eq!(req.role, "coder");
    assert_eq!(req.vars["issue"], "212");
    assert_eq!(req.prompt, "start with the tests");
    assert_eq!(req.cwd, "/usr");
    assert_eq!(req.from_dir, "/usr");
    assert_eq!(req.name, "");
    // Not a plain spawn, and the sheet closed.
    assert!(!fake.calls().iter().any(|c| matches!(c, Call::Spawn { .. })));
    assert!(s.ws.read_with(s.cx, |w, _| w.sheet().is_none()));
}

#[gpui::test]
fn edit_as_command_leaves_the_role_for_a_plain_spawn(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr");
    click(&mut s, "role-2");
    assert_eq!(selected_role(&mut s).as_deref(), Some("claude"));
    click(&mut s, "edit-as-command");
    assert_eq!(selected_role(&mut s), None);
    assert_eq!(sheet_text(&mut s, |sh| sh.command.clone()), "claude");
    s.cx.simulate_keystrokes("cmd-enter");
    let req = last_spawn(&fake);
    assert_eq!(req.program, "claude");
    assert!(!req.labels.contains_key("fleet.role"));
    assert!(role_spawns(&fake).is_empty());
}

#[gpui::test]
fn the_chooser_starts_a_role_or_opens_the_sheet_for_its_vars(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(7, "/w/fleetd", 1)]);
    click(&mut s, "tab-7");
    s.cx.simulate_keystrokes("cmd-d");
    s.cx.run_until_parked();
    // Listed when the chooser opened, from its folder; the rows follow.
    assert_eq!(role_lists(&fake), ["/w/fleetd"]);
    let titles = s.ws.read_with(s.cx, |w, cx| {
        let chooser = w.chooser(PaneId(2)).expect("chooser").read(cx);
        chooser
            .chooser()
            .rows()
            .iter()
            .map(|r| r.title.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(titles[3..], ["overseer", "coder…", "Claude"]);
    // No vars: at once, in the chooser's folder.
    s.cx.simulate_keystrokes("6");
    s.cx.run_until_parked();
    let req = role_spawns(&fake).pop().expect("a role spawn");
    assert_eq!(req.role, "claude");
    assert_eq!(req.cwd, "/w/fleetd");

    // With vars: the sheet, the role selected, the caret in its var.
    click(&mut s, "tab-7");
    s.cx.simulate_keystrokes("cmd-d");
    s.cx.run_until_parked();
    s.cx.simulate_keystrokes("5");
    s.cx.run_until_parked();
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), "/w/fleetd");
    s.cx.simulate_input("9");
    assert_eq!(
        var_field(&mut s, 0).read_with(s.cx, |f, _| f.text().to_owned()),
        "9"
    );
    assert_eq!(role_spawns(&fake).len(), 1, "nothing started yet");
}

#[gpui::test]
fn the_palette_lists_roles_by_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.run_until_parked();
    // The list arrived while the palette was open: its rows follow.
    let items = s.ws.read_with(s.cx, |w, cx| {
        w.palette()
            .expect("open")
            .read(cx)
            .picker()
            .items()
            .iter()
            .map(|i| (i.key.clone(), i.title.clone()))
            .collect::<Vec<_>>()
    });
    assert!(
        items.contains(&("role:coder".to_owned(), "New coder…".to_owned())),
        "{items:?}"
    );
    assert!(!items.iter().any(|(k, _)| k == "role:broken"));
    s.cx.simulate_input("new coder");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
}

#[gpui::test]
fn duplicate_of_a_role_agent_selects_its_role_with_the_snapshot(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut snap_info = info("coder", RoleSource::RoleProject, &["issue"]);
    snap_info.spec.as_mut().unwrap().description = "Codes".into();
    *fake.snapshot.lock().unwrap() = Some(RoleSnapshot {
        role: Some(snap_info),
        vars: HashMap::from([("issue".to_owned(), "212".to_owned())]),
        prompt: "go".into(),
        ..Default::default()
    });
    let mut s = setup(cx, &fake, dir.path());
    let mut agent = named(3, "coder-otter", &[("fleet.role", "coder")]);
    agent.info.program = "claude".into();
    agents(&mut s, &fake, vec![agent]);
    // The role chip, apart from the label chips.
    assert!(drawn(&mut s, "tab-3-role"));
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(
        var_field(&mut s, 0).read_with(s.cx, |f, _| f.text().to_owned()),
        "212"
    );
    assert_eq!(sheet_text(&mut s, |sh| sh.prompt.clone()), "go");
    s.cx.simulate_keystrokes("escape");

    // The role no longer resolves: the command prefill, with a note.
    *fake.roles.lock().unwrap() = Some(RoleList::default());
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_role(&mut s), None);
    assert_eq!(sheet_text(&mut s, |sh| sh.command.clone()), "claude");
    assert!(drawn(&mut s, "sheet-note"));
}

#[gpui::test]
fn save_as_role_writes_a_user_role_and_asks_before_replacing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.save_results.lock().unwrap() = vec![Err("role \"build\" exists".into()), Ok(())];
    let mut s = setup(cx, &fake, dir.path());
    let mut agent = named(3, "build-otter", &[("team", "gui")]);
    agent.info.program = "claude".into();
    agent.info.args = vec!["--continue".into()];
    agents(&mut s, &fake, vec![agent]);
    assert!(row_items(&mut s, 3).contains(&RowMenuItem::SaveAsRole));
    pick_row(&mut s, 3, RowMenuItem::SaveAsRole);
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.save_role_sheet().cloned())
            .expect("open");
    let name = sheet.read_with(s.cx, |sh, cx| sh.name.read(cx).text().to_owned());
    assert_eq!(name, "build");
    click(&mut s, "save-role-save");
    let saves: Vec<fleet_proto::SaveRole> = fake
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::SaveRole(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(saves.len(), 1);
    assert!(!saves[0].replace);
    let spec = saves[0].spec.clone().unwrap();
    assert_eq!(spec.program, ["claude", "--continue"]);
    assert_eq!(spec.labels["team"], "gui");
    // It exists: the sheet stays and asks; the second Save replaces.
    let replace = sheet.read_with(s.cx, |sh, _| sh.replace);
    assert!(replace);
    click(&mut s, "save-role-save");
    let last = fake
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::SaveRole(r) => Some(r),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(last.replace);
    assert!(s.ws.read_with(s.cx, |w, _| w.save_role_sheet().is_none()));
    let notice = s.app.read_with(s.cx, |a, _| a.notice().map(str::to_owned));
    assert!(notice.unwrap().contains("build"));
    assert!(drawn(&mut s, "toast-show-settings"));
}

fn can_spawn(s: &mut Setup<'_>) -> bool {
    s.ws.read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).can_spawn())
}

fn unavailable(s: &mut Setup<'_>) -> Option<bool> {
    s.ws.read_with(s.cx, |w, cx| {
        w.sheet()
            .unwrap()
            .read(cx)
            .role
            .as_ref()
            .map(|r| r.unavailable)
    })
}

/// Waits out the sheet's folder debounce.
fn folder_still(s: &mut Setup<'_>) {
    s.cx.executor().advance_clock(Duration::from_millis(500));
    s.cx.run_until_parked();
}

/// `/w/a` has the project role coder; `/w/b` does not.
fn two_folders(fake: &Fake) {
    let mut by_dir = fake.roles_by_dir.lock().unwrap();
    by_dir.insert("/usr".into(), fixture());
    let mut b = fixture();
    b.roles.retain(|r| r.spec.as_ref().unwrap().name != "coder");
    by_dir.insert("/usr/share".into(), b);
}

#[gpui::test]
fn each_view_shows_the_roles_of_its_own_folder(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    two_folders(&fake);
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![row(7, "/usr", 1), row(8, "/usr/share", 2)],
    );
    // The palette on /w/a's agent lists coder.
    click(&mut s, "tab-7");
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.run_until_parked();
    let keys = s.ws.read_with(s.cx, |w, cx| {
        let p = w.palette().expect("open").read(cx);
        p.picker()
            .items()
            .iter()
            .map(|i| i.key.clone())
            .collect::<Vec<_>>()
    });
    assert!(keys.contains(&"role:coder".to_owned()));
    s.cx.simulate_keystrokes("escape");
    // A chooser on /w/b's agent does not, and a later list from /w/a
    // (another view) does not change its rows.
    click(&mut s, "tab-8");
    s.cx.simulate_keystrokes("cmd-d");
    s.cx.run_until_parked();
    let chooser_titles = |s: &mut Setup<'_>| {
        s.ws.read_with(s.cx, |w, cx| {
            let pane = w.choosers.keys().copied().next().expect("a chooser");
            let c = w.chooser(pane).unwrap().read(cx);
            c.chooser()
                .rows()
                .iter()
                .map(|r| r.title.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(chooser_titles(&mut s)[3..], ["overseer", "Claude"]);
    s.app.update(s.cx, |a, cx| a.fetch_roles("/usr", cx));
    s.cx.run_until_parked();
    assert_eq!(chooser_titles(&mut s)[3..], ["overseer", "Claude"]);
    s.cx.simulate_keystrokes("escape");

    // The palette's "New coder…" opens the sheet on /usr, where the role
    // is, and spawns from there.
    click(&mut s, "tab-7");
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.run_until_parked();
    s.cx.simulate_input("new coder");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), "/usr");
    s.cx.simulate_input("5");
    s.cx.simulate_keystrokes("enter");
    let req = role_spawns(&fake).pop().expect("a role spawn");
    assert_eq!(req.role, "coder");
    assert_eq!(req.from_dir, "/usr");
}

#[gpui::test]
fn a_selected_role_survives_a_folder_without_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    two_folders(&fake);
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr");
    folder_still(&mut s);
    click(&mut s, "role-1");
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    s.cx.simulate_input("212");
    assert!(can_spawn(&mut s));
    // Another folder (or a half-typed path) without the role: it stays,
    // its value too, but cannot be spawned from there.
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr/share");
    folder_still(&mut s);
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(unavailable(&mut s), Some(true));
    assert!(!can_spawn(&mut s));
    assert!(drawn(&mut s, "sheet-note"));
    s.cx.simulate_keystrokes("enter");
    assert!(role_spawns(&fake).is_empty());
    // Back where it is listed: available again, the value kept.
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr");
    folder_still(&mut s);
    assert_eq!(unavailable(&mut s), Some(false));
    assert_eq!(
        var_field(&mut s, 0).read_with(s.cx, |f, _| f.text().to_owned()),
        "212"
    );
    assert!(can_spawn(&mut s));
}

#[gpui::test]
fn a_roles_own_folder_replaces_only_a_default_one(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut list = fixture();
    list.roles[2].spec.as_mut().unwrap().cwd = "/w/coder-home".into();
    *fake.roles.lock().unwrap() = Some(list);
    *fake.snapshot.lock().unwrap() = Some(RoleSnapshot {
        role: Some(info("coder", RoleSource::RoleProject, &["issue"])),
        vars: HashMap::from([("issue".to_owned(), "1".to_owned())]),
        explicit_cwd: "/w/given".into(),
        ..Default::default()
    });
    let mut s = setup(cx, &fake, dir.path());
    // A default folder (the most recent one): the role's own replaces it.
    agents(&mut s, &fake, vec![row(7, "/w/recent", 1)]);
    s.cx.simulate_keystrokes("cmd-n");
    s.cx.run_until_parked();
    click(&mut s, "role-1");
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), "");
    s.cx.simulate_keystrokes("escape");
    // A given folder (Duplicate's explicit cwd) stays.
    let mut agent = named(3, "coder-otter", &[("fleet.role", "coder")]);
    agent.info.cwd = "/w/given".into();
    agents(&mut s, &fake, vec![agent]);
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), "/w/given");
    s.cx.simulate_keystrokes("escape");
    // The chooser's folder stays too, with vars as without.
    agents(&mut s, &fake, vec![row(7, "/w/recent", 1)]);
    click(&mut s, "tab-7");
    s.cx.simulate_keystrokes("cmd-d");
    s.cx.run_until_parked();
    s.cx.simulate_keystrokes("5");
    s.cx.run_until_parked();
    assert_eq!(selected_role(&mut s).as_deref(), Some("coder"));
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), "/w/recent");
}

#[gpui::test]
fn a_failed_list_falls_back_to_the_presets_with_a_note(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.roles_error.lock().unwrap() = Some("connection refused".into());
    let config = GuiConfig {
        presets: Some(vec![Preset {
            name: "Claude".into(),
            command: vec!["claude".into()],
            labels: Default::default(),
        }]),
        ..GuiConfig::default()
    };
    let mut s = setup_with(cx, &fake, dir.path(), config);
    let mut agent = named(3, "coder-otter", &[("fleet.role", "coder")]);
    agent.info.program = "claude".into();
    agents(&mut s, &fake, vec![agent]);
    *fake.snapshot.lock().unwrap() = Some(RoleSnapshot {
        role: Some(info("coder", RoleSource::RoleProject, &[])),
        ..Default::default()
    });
    // Duplicate's role cannot be found: the command, with a note.
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_role(&mut s), None);
    assert!(drawn(&mut s, "roles-note"));
    assert!(drawn(&mut s, "sheet-note"));
    assert_eq!(sheet_text(&mut s, |sh| sh.command.clone()), "claude");
    // The presets are the buttons.
    assert!(drawn(&mut s, "role-0"));
}

#[gpui::test]
fn a_worktree_role_locks_new_worktree_without_a_slug(cx: &mut TestAppContext) {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    let repo_dir = repo.path().to_string_lossy().into_owned();
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut list = fixture();
    list.roles[3].spec.as_mut().unwrap().worktree = true;
    *fake.roles.lock().unwrap() = Some(list);
    let mut s = setup(cx, &fake, dir.path());
    s.app.update(s.cx, |a, _| {
        a.set_actions(crate::core::worktree::Actions::Listed(vec![
            fleet_proto::ActionSpec {
                name: crate::core::worktree::NEW_AGENT.into(),
                ..Default::default()
            },
        ]))
    });
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), &repo_dir);
    folder_still(&mut s);
    assert!(!drawn(&mut s, "worktree-slug"), "unchecked");
    click(&mut s, "new-worktree");
    assert!(drawn(&mut s, "worktree-slug"), "a plain spawn has a Slug");
    // Unchecked again: the role checks it.
    click(&mut s, "new-worktree");
    click(&mut s, "role-2");
    assert_eq!(selected_role(&mut s).as_deref(), Some("claude"));
    let locked =
        s.ws.read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).worktree_locked());
    assert!(locked);
    // Checked and locked: a click does not uncheck it. (No Slug: the
    // daemon names the worktree after the agent.)
    click(&mut s, "new-worktree");
    assert!(drawn(&mut s, "new-worktree"));
    assert!(s.ws.read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).worktree_locked()));
    assert!(
        !s.ws
            .read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).shows_slug())
    );
    s.cx.simulate_keystrokes("enter");
    let req = role_spawns(&fake).pop().expect("a role spawn");
    assert!(req.new_worktree);
}

/// `fixture` with `models` on the built-in Claude (`role-2`) and the
/// overseer (`role-0`).
fn modelled() -> RoleList {
    let mut list = fixture();
    list.roles[0].spec.as_mut().unwrap().models = vec!["fable".into(), "opus".into()];
    list.roles[3].spec.as_mut().unwrap().models = vec!["opus".into(), "sonnet".into()];
    list
}

fn sheet_note(s: &mut Setup<'_>) -> Option<String> {
    s.ws.read_with(s.cx, |w, cx| w.sheet().unwrap().read(cx).note.clone())
}

fn selected_model(s: &mut Setup<'_>) -> String {
    s.ws.read_with(s.cx, |w, cx| {
        let sheet = w.sheet().unwrap().read(cx);
        sheet.role.as_ref().unwrap().selection.model().to_owned()
    })
}

#[gpui::test]
fn the_sheet_offers_the_roles_models_the_first_as_the_default(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.roles.lock().unwrap() = Some(modelled());
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/usr");
    folder_still(&mut s);
    // A role without models has no picker (checked first: bounds stay).
    click(&mut s, "role-1");
    assert!(!drawn(&mut s, "models"));
    click(&mut s, "role-2");
    assert!(drawn(&mut s, "models"));
    assert_eq!(selected_model(&mut s), "opus");
    click(&mut s, "model-1");
    assert_eq!(selected_model(&mut s), "sonnet");
    // A newer list keeps the pick.
    s.app.update(s.cx, |a, cx| a.fetch_roles("/usr", cx));
    s.cx.run_until_parked();
    assert_eq!(selected_model(&mut s), "sonnet");
    // Another role starts on its own default, even one it also lists.
    click(&mut s, "role-0");
    assert_eq!(selected_model(&mut s), "fable");
    click(&mut s, "role-2");
    click(&mut s, "model-1");
    click(&mut s, "new-agent-spawn");
    let req = role_spawns(&fake).pop().expect("a role spawn");
    assert_eq!(
        (req.role.as_str(), req.model.as_str()),
        ("claude", "sonnet")
    );
}

#[gpui::test]
fn duplicate_keeps_the_snapshots_model(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    *fake.roles.lock().unwrap() = Some(modelled());
    let snapshot = |model: &str| RoleSnapshot {
        role: Some(info("claude", RoleSource::RoleBuiltin, &[])),
        model: model.into(),
        ..Default::default()
    };
    *fake.snapshot.lock().unwrap() = Some(snapshot("sonnet"));
    let mut s = setup(cx, &fake, dir.path());
    let mut agent = named(3, "claude-otter", &[("fleet.role", "claude")]);
    agent.info.program = "claude".into();
    agent.info.cwd = "/usr".into();
    agents(&mut s, &fake, vec![agent]);
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_model(&mut s), "sonnet");
    assert_eq!(sheet_note(&mut s), None);
    // The caret is in the prompt box: ⌘↩ spawns.
    s.cx.simulate_keystrokes("cmd-enter");
    assert_eq!(role_spawns(&fake).pop().expect("a spawn").model, "sonnet");

    // No longer listed: the default, with a note that a pick clears.
    *fake.snapshot.lock().unwrap() = Some(snapshot("haiku"));
    pick_row(&mut s, 3, RowMenuItem::Duplicate);
    assert_eq!(selected_model(&mut s), "opus");
    assert!(drawn(&mut s, "sheet-note"));
    assert!(
        sheet_note(&mut s)
            .unwrap()
            .starts_with("haiku is no longer")
    );
    // A newer list keeps the note.
    s.app.update(s.cx, |a, cx| a.fetch_roles("/usr", cx));
    s.cx.run_until_parked();
    assert!(sheet_note(&mut s).is_some());
    click(&mut s, "model-1");
    assert_eq!(selected_model(&mut s), "sonnet");
    // (Not `drawn`: debug bounds outlive an element that is gone.)
    assert_eq!(sheet_note(&mut s), None);
    click(&mut s, "new-agent-spawn");
    assert_eq!(role_spawns(&fake).pop().expect("a spawn").model, "sonnet");
}

#[gpui::test]
fn save_as_role_can_clear_the_models_for_another_program(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut snap_info = info("coder", RoleSource::RoleUser, &[]);
    snap_info.spec.as_mut().unwrap().models = vec!["opus".into(), "sonnet".into()];
    *fake.snapshot.lock().unwrap() = Some(RoleSnapshot {
        role: Some(snap_info),
        model: "opus".into(),
        ..Default::default()
    });
    let mut s = setup(cx, &fake, dir.path());
    let mut agent = named(3, "coder-otter", &[("fleet.role", "coder")]);
    agent.info.program = "claude".into();
    agents(&mut s, &fake, vec![agent]);
    pick_row(&mut s, 3, RowMenuItem::SaveAsRole);
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.save_role_sheet().cloned())
            .expect("open");
    assert!(drawn(&mut s, "save-role-models"));
    let (command, models) = sheet.read_with(s.cx, |sh, _| (sh.command.clone(), sh.models.clone()));
    assert_eq!(
        models.read_with(s.cx, |f, _| f.text().to_owned()),
        "opus, sonnet"
    );
    command.update(s.cx, |f, cx| f.set_text("sh".to_owned(), cx));
    models.update(s.cx, |f, cx| f.set_text(String::new(), cx));
    click(&mut s, "save-role-save");
    let saved = fake
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::SaveRole(r) => r.spec,
            _ => None,
        })
        .expect("a save");
    assert_eq!(saved.program, ["sh"]);
    assert!(saved.models.is_empty());
}
