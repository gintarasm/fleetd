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
    assert!(!s.app.read_with(s.cx, |a, _| a.roles_listed()));
    // The first use asks, from the sheet's folder.
    s.cx.simulate_keystrokes("cmd-n");
    s.cx.run_until_parked();
    assert_eq!(role_lists(&fake), ["/w/fleetd"]);
    assert!(s.app.read_with(s.cx, |a, _| a.roles_listed()));
}

#[gpui::test]
fn the_sheet_selects_a_role_and_sends_spawn_role(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_roles(&fake);
    let mut s = setup(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-n");
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/w/fleetd");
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
    assert_eq!(req.cwd, "/w/fleetd");
    assert_eq!(req.from_dir, "/w/fleetd");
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
    set_sheet_text(&mut s, |sh| sh.dir.clone(), "/w/fleetd");
    click(&mut s, "role-2");
    assert_eq!(selected_role(&mut s).as_deref(), Some("claude"));
    click(&mut s, "edit-as-command");
    assert_eq!(selected_role(&mut s), None);
    assert_eq!(sheet_text(&mut s, |sh| sh.command.clone()), "claude");
    s.cx.simulate_keystrokes("enter");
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
