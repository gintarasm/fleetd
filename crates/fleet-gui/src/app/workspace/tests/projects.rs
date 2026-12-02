//! Projects in the window (projects spec §4): fetching after the first
//! frame, switching views and their tabs, the sidebar and graph filter,
//! badges, notifications, spawning in a project, Settings › Projects.

use super::*;
use crate::core::projects::View;
use fleet_proto::action_result::Outcome;
use fleet_proto::{ActionData, ActionDone, ActionRefused, ActionResult, ActionSpec};

const LS: &str = r#"{"projects":[
    {"name":"fleetd","folders":["/dev/fleetd"],"default_folder":null,"aliases":[]},
    {"name":"rent","folders":["/dev/rent","/dev/rent-api"],"default_folder":"/dev/rent-api","aliases":["rentweb"]}
]}"#;

fn spec(name: &str) -> ActionSpec {
    ActionSpec {
        name: name.into(),
        title: name.into(),
        ..Default::default()
    }
}

fn done(message: &str) -> ActionResult {
    ActionResult {
        outcome: Some(Outcome::Done(ActionDone {
            message: message.into(),
        })),
    }
}

/// A daemon with the projects workflow, listing `json`.
fn with_projects(fake: &Fake, json: &str) {
    *fake.actions.lock().unwrap() = [
        "projects.ls",
        "projects.new",
        "projects.edit",
        "projects.delete",
    ]
    .map(spec)
    .to_vec();
    answer_ls(fake, json);
    let mut answers = fake.action_answers.lock().unwrap();
    for a in ["projects.new", "projects.edit", "projects.delete"] {
        answers.insert(a.into(), done("ok"));
    }
}

fn answer_ls(fake: &Fake, json: &str) {
    fake.action_answers.lock().unwrap().insert(
        "projects.ls".into(),
        ActionResult {
            outcome: Some(Outcome::Data(ActionData { json: json.into() })),
        },
    );
}

/// The connection came up: actions are listed, then the projects.
fn connect(s: &mut Setup<'_>) {
    s.ui.try_send(UiEvent::Connection(ConnState::Connected))
        .unwrap();
    s.cx.run_until_parked();
}

fn ls_runs(fake: &Fake) -> usize {
    fake.runs
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.name == "projects.ls")
        .count()
}

fn agents_in_projects() -> Vec<AgentRow> {
    vec![
        row(1, "/dev/fleetd", 1),
        row(2, "/dev/rent/web", 2),
        project(row(3, "/elsewhere", 3), "rentweb"),
        row(4, "/tmp/other", 4),
    ]
}

fn switch(s: &mut Setup<'_>, view: View) {
    s.ws.update_in(s.cx, |ws, window, cx| ws.switch_project(view, window, cx));
    s.cx.run_until_parked();
}

fn named_view(p: &str) -> View {
    Some(p.to_owned())
}

/// [`LS`] and [`agents_in_projects`] with `/dev` moved under `root`,
/// where the folders New agent spawns into exist.
fn under(root: &str, path: &str) -> String {
    path.replace("/dev/", &format!("{root}/"))
}

fn setup_projects<'a>(cx: &'a mut TestAppContext, fake: &Arc<Fake>, dir: &Path) -> Setup<'a> {
    setup_projects_with(cx, fake, dir, LS)
}

/// As [`setup_projects`], with the projects `ls`.
fn setup_projects_with<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<Fake>,
    dir: &Path,
    ls: &str,
) -> Setup<'a> {
    with_projects(fake, ls);
    let mut s = setup(cx, fake, dir);
    connect(&mut s);
    list(&mut s, fake, agents_in_projects());
    s
}

#[gpui::test]
fn projects_fetched_after_first_paint_not_at_launch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_projects(&fake, LS);
    // No window yet: the app is up, actions known, nothing fetched.
    let app = app_state(cx, &fake, dir.path());
    app.update(cx, |a, cx| {
        a.set_actions(crate::core::worktree::Actions::Listed(vec![spec(
            "projects.ls",
        )]));
        a.fetch_projects(cx);
    });
    cx.run_until_parked();
    assert_eq!(ls_runs(&fake), 0, "fetched before the first frame");
    // The first frame: fetched once.
    app.update(cx, |a, cx| a.first_painted(cx));
    cx.run_until_parked();
    assert_eq!(ls_runs(&fake), 1);
    assert!(app.read_with(cx, |a, _| a.projects_listed()));
    app.update(cx, |a, cx| a.first_painted(cx));
    cx.run_until_parked();
    assert_eq!(ls_runs(&fake), 1);
}

#[gpui::test]
fn a_window_fetches_once_connected_and_an_old_daemon_never(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_projects(&fake, LS);
    let mut s = setup(cx, &fake, dir.path());
    assert_eq!(ls_runs(&fake), 0, "not at launch");
    connect(&mut s);
    assert_eq!(ls_runs(&fake), 1);
    let names: Vec<String> = s.app.read_with(s.cx, |a, _| {
        a.projects().iter().map(|p| p.name.clone()).collect()
    });
    assert_eq!(names, ["fleetd", "rent"]);
    // The picker shows.
    assert!(drawn(&mut s, "project-picker"));

    let dir = tempfile::tempdir().unwrap();
    let old = Arc::new(Fake::default());
    let mut s2 = setup(s.cx, &old, dir.path());
    connect(&mut s2);
    assert!(old.runs.lock().unwrap().is_empty());
    assert!(!drawn(&mut s2, "project-picker"));
}

#[gpui::test]
fn sidebar_shows_current_project_only(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    // All shows everything.
    let mut all = tabs_drawn(&mut s);
    all.sort();
    assert_eq!(all, [1, 2, 3, 4]);
    switch(&mut s, named_view("rent"));
    let mut rent = tabs_drawn(&mut s);
    rent.sort();
    // By folder, and by an alias label.
    assert_eq!(rent, [2, 3]);
    switch(&mut s, named_view("fleetd"));
    assert_eq!(tabs_drawn(&mut s), [1]);
    switch(&mut s, None);
    assert_eq!(tabs_drawn(&mut s).len(), 4);
}

#[gpui::test]
fn deleted_project_agents_show_in_all(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    // rent is deleted elsewhere: the window shows All, nothing panics.
    answer_ls(
        &fake,
        r#"{"projects":[{"name":"fleetd","folders":["/dev/fleetd"]}]}"#,
    );
    s.app.update(s.cx, |a, cx| a.fetch_projects(cx));
    s.cx.run_until_parked();
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
    assert_eq!(tabs_drawn(&mut s).len(), 4);
    let of = s
        .app
        .read_with(s.cx, |a, _| a.membership().project_of(3).map(str::to_owned));
    assert_eq!(of, None);
}

#[gpui::test]
fn membership_recomputed_only_on_list_change(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    let computed = |s: &mut Setup<'_>| s.app.read_with(s.cx, |a, _| a.membership().computed());
    let before = computed(&mut s);
    for _ in 0..5 {
        s.ws.update(s.cx, |_, cx| cx.notify());
        s.cx.run_until_parked();
    }
    assert_eq!(computed(&mut s), before, "recomputed by a redraw");
    // The same list again, output only (quiet), and an exit: no input
    // changed.
    list(&mut s, &fake, agents_in_projects());
    let mut rows = agents_in_projects();
    rows[1].last_line = "building…".into();
    rows[1].last_output_unix_ms = Some(5);
    list(&mut s, &fake, rows.clone());
    rows[3].info.set_state(AgentState::Exited);
    list(&mut s, &fake, rows.clone());
    assert_eq!(
        computed(&mut s),
        before,
        "recomputed without an input change"
    );
    // The shown rows still follow the output.
    let line = s.app.read_with(s.cx, |a, _| {
        a.shown_agents()
            .iter()
            .find(|r| r.info.id == 2)
            .map(|r| r.last_line.clone())
    });
    assert_eq!(line.as_deref(), Some("building…"));
    // A cwd change is an input.
    rows[3].info.cwd = "/dev/rent".into();
    list(&mut s, &fake, rows);
    assert_eq!(computed(&mut s), before + 1);
    let mut rent = tabs_drawn(&mut s);
    rent.sort();
    assert_eq!(rent, [2, 3, 4]);
}

#[gpui::test]
fn a_project_view_shows_whole_trees_by_their_root(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    let child = |id: u64, cwd: &str, parent: u64| {
        let mut r = row(id, cwd, id as i64);
        r.info
            .labels
            .insert("fleet.parent".into(), parent.to_string());
        r
    };
    let mut rows = agents_in_projects();
    // fleetd's agent 1 has a child in /tmp: it stays in fleetd.
    rows.push(child(5, "/tmp/scratch", 1));
    // Agent 4 (in no project) has a child in rent's folder: not in rent.
    rows.push(child(6, "/dev/rent/web", 4));
    list(&mut s, &fake, rows);
    switch(&mut s, named_view("fleetd"));
    let mut fleetd = tabs_drawn(&mut s);
    fleetd.sort();
    assert_eq!(fleetd, [1, 5]);
    switch(&mut s, named_view("rent"));
    let mut rent = tabs_drawn(&mut s);
    rent.sort();
    assert_eq!(rent, [2, 3]);
    switch(&mut s, None);
    assert_eq!(tabs_drawn(&mut s).len(), 6);
}

#[gpui::test]
fn graph_boxes_use_project_of_in_all(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup_projects(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-shift-g");
    s.cx.run_until_parked();
    let titles: Vec<String> = s.ws.read_with(s.cx, |w, cx| {
        w.graph()
            .read(cx)
            .layout()
            .boxes
            .iter()
            .filter(|b| b.kind == crate::core::graph_layout::BoxKind::Project)
            .map(|b| b.title.clone())
            .collect()
    });
    // Agent 3 (labelled with rent's old name) is in rent's box.
    assert!(titles.contains(&"rent".to_owned()), "{titles:?}");
    assert!(titles.contains(&"fleetd".to_owned()), "{titles:?}");
    assert!(!titles.iter().any(|t| t == "rentweb"), "{titles:?}");
}

#[gpui::test]
fn switch_saves_and_restores_each_projects_tabs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-d");
    let all_panes = panes(&mut s);
    assert_eq!(all_panes.len(), 2);
    switch(&mut s, named_view("rent"));
    // Never opened: one empty pane, its id new.
    let rent = panes(&mut s);
    assert_eq!(rent.len(), 1);
    assert!(!all_panes.contains(&rent[0]));
    assert!(fake.calls().contains(&Call::Open(rent[0], None)));
    s.cx.simulate_keystrokes("cmd-alt-t");
    let rent_tabs = s.app.read_with(s.cx, |a, _| a.tabs().len());
    assert_eq!(rent_tabs, 2);
    // Nothing was detached or killed by switching.
    switch(&mut s, None);
    assert_eq!(panes(&mut s), all_panes);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Close(_) | Call::Kill(_))),
        "{:?}",
        fake.calls()
    );
    // rent's tabs wait, attached.
    let parked = s.app.read_with(s.cx, |a, _| {
        a.parked_tabs(&named_view("rent")).map(|t| t.len())
    });
    assert_eq!(parked, Some(2));
    switch(&mut s, named_view("rent"));
    assert_eq!(s.app.read_with(s.cx, |a, _| a.tabs().len()), 2);

    // Saved: a new window opens on rent, with its tabs; All kept apart.
    s.cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
    s.cx.run_until_parked();
    let state = GuiState::load(dir.path());
    assert_eq!(state.current_project(&Target::Local), Some("rent"));
    assert_eq!(state.project_tabs["local"]["rent"].tabs.len(), 2);
    let all = crate::core::layout::Layout::from_saved(&state.tabs["local"].tabs[0]);
    assert_eq!(all.panes(), all_panes);
}

#[gpui::test]
fn the_saved_project_opens_at_launch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = GuiState::default();
    let mut all = crate::core::tabs::Tabs::single();
    all.set_agent(PaneId(1), Some(1));
    let mut rent = crate::core::tabs::Tabs::single_at(PaneId(5));
    rent.set_agent(PaneId(5), Some(2));
    state.set_project_tabs(&Target::Local, None, &all);
    state.set_project_tabs(&Target::Local, Some("rent"), &rent);
    state.set_current_project(&Target::Local, Some("rent"));
    state.save(dir.path()).unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    assert_eq!(panes(&mut s), [PaneId(5)]);
    assert_eq!(shown(&mut s, PaneId(5)), Some(2));
    // All's pane is opened only once All is shown.
    assert!(!fake.calls().contains(&Call::Open(PaneId(1), Some(1))));
    switch(&mut s, None);
    assert_eq!(shown(&mut s, PaneId(1)), Some(1));
    // A new pane never reuses a saved id.
    s.cx.simulate_keystrokes("cmd-d");
    assert!(
        panes(&mut s).iter().all(|p| p.0 != 5),
        "{:?}",
        panes(&mut s)
    );
}

#[gpui::test]
fn old_state_opens_as_all(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = GuiState::default();
    let mut tabs = crate::core::tabs::Tabs::single();
    tabs.set_agent(PaneId(1), Some(7));
    state.set_tabs(&Target::Local, &tabs);
    state.save(dir.path()).unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
    assert_eq!(shown(&mut s, PaneId(1)), Some(7));
}

#[gpui::test]
fn badge_counts_waiting_in_other_projects(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    // Agent 2 (rent) waits at a prompt.
    let mut waiting = row(2, "/dev/rent/web", 2);
    waiting.last_line = "❯ ".into();
    waiting.last_output_unix_ms = Some(1);
    let mut rows = agents_in_projects();
    rows[1] = waiting;
    list(&mut s, &fake, rows);
    s.app.update(s.cx, |a, cx| a.refresh_status(cx));
    let badge = s.app.read_with(s.cx, |a, _| {
        a.badges().get("rent").copied().unwrap_or_default()
    });
    assert_eq!(badge.needs_you, 1);
    let text = s.app.read_with(s.cx, |a, _| {
        crate::core::projects::bar_badge(a.badges(), a.project())
    });
    assert_eq!(text.as_deref(), Some("rent • 1 needs you"));
    assert!(drawn(&mut s, "project-badge"));
}

#[gpui::test]
fn notification_click_switches_project_then_focuses_agent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    s.ws.update_in(s.cx, |ws, window, cx| ws.reveal_in_project(2, window, cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("rent")
    );
    let pane = focused(&mut s);
    assert_eq!(shown(&mut s, pane), Some(2));
    assert!(fake.calls().contains(&Call::Attach(pane, 2)));
    // An agent in no project: All.
    s.ws.update_in(s.cx, |ws, window, cx| ws.reveal_in_project(4, window, cx));
    s.cx.run_until_parked();
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
    // In All nothing switches.
    s.ws.update_in(s.cx, |ws, window, cx| ws.reveal_in_project(1, window, cx));
    s.cx.run_until_parked();
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
}

#[gpui::test]
fn new_agent_in_project_defaults_to_default_folder_and_stamps_label(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let root = real_dir(dir.path(), "dev");
    let api = real_dir(dir.path(), "dev/rent-api");
    let mut s = setup_projects_with(cx, &fake, dir.path(), &under(&root, LS));
    switch(&mut s, named_view("rent"));
    s.cx.simulate_keystrokes("cmd-n");
    assert_eq!(sheet_text(&mut s, |sh| sh.dir.clone()), api);
    s.cx.simulate_keystrokes("enter");
    let req = last_spawn(&fake);
    assert_eq!(req.cwd, api);
    assert!(!req.labels.contains_key("project"));
    // The spawn lands as agent 9, listed in the project's folder: it is
    // stamped once, after the spawn.
    let pane = focused(&mut s);
    attach_model(&fake, pane, 9);
    s.ui.try_send(UiEvent::PaneChanged(pane)).unwrap();
    s.cx.run_until_parked();
    let mut rows = agents_in_projects();
    rows.push(row(9, &api, 9));
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows);
    let stamps: Vec<_> = fake
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::SetLabels(..)))
        .collect();
    assert_eq!(
        stamps,
        [Call::SetLabels(
            9,
            vec![("project".into(), "rent".into())],
            vec![]
        )]
    );
}

#[gpui::test]
fn an_agents_child_and_a_labelled_spawn_are_not_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.app.update(s.cx, |a, _| {
        a.stamp_later(10);
        a.stamp_later(11);
    });
    let mut rows = agents_in_projects();
    let mut child = row(10, "/dev/rent", 10);
    child.info.labels.insert("fleet.parent".into(), "1".into());
    rows.push(child);
    rows.push(project(row(11, "/dev/rent", 11), "fleetd"));
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows);
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::SetLabels(..))),
        "{:?}",
        fake.calls()
    );
}

#[gpui::test]
fn new_terminal_in_a_project_starts_in_its_folder(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = GuiState::default();
    state.recent_dirs.insert("local".into(), vec!["/r1".into()]);
    state.save(dir.path()).unwrap();
    let fake = Arc::new(Fake::default());
    with_projects(&fake, LS);
    let mut s = setup(cx, &fake, dir.path());
    connect(&mut s);
    switch(&mut s, named_view("fleetd"));
    s.cx.simulate_keystrokes("cmd-t");
    assert_eq!(last_spawn(&fake).cwd, "/dev/fleetd");
    switch(&mut s, None);
    s.cx.simulate_keystrokes("cmd-t");
    assert_eq!(last_spawn(&fake).cwd, "/r1");
}

#[gpui::test]
fn the_picker_lists_projects_and_switches(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup_projects(cx, &fake, dir.path());
    let before = ls_runs(&fake);
    s.cx.simulate_keystrokes("cmd-alt-p");
    s.cx.run_until_parked();
    let picker =
        s.ws.read_with(s.cx, |w, _| w.palette().cloned())
            .expect("picker open");
    // The list is fetched again as it opens.
    assert_eq!(ls_runs(&fake), before + 1);
    let titles: Vec<String> = picker.read_with(s.cx, |p, _| {
        p.picker().items().iter().map(|i| i.title.clone()).collect()
    });
    assert_eq!(
        titles,
        ["Switch to Project fleetd", "Switch to Project rent"]
    );
    s.cx.simulate_input("rent");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("rent")
    );
}

#[gpui::test]
fn a_rename_moves_saved_tabs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    s.cx.simulate_keystrokes("cmd-d");
    let fleetd_panes = panes(&mut s);
    switch(&mut s, None);
    // Renamed elsewhere (`fleet project edit fleetd --rename core`).
    answer_ls(
        &fake,
        r#"{"projects":[{"name":"core","folders":["/dev/fleetd"],"aliases":["fleetd"]}]}"#,
    );
    s.app.update(s.cx, |a, cx| a.fetch_projects(cx));
    s.cx.run_until_parked();
    switch(&mut s, named_view("core"));
    assert_eq!(panes(&mut s), fleetd_panes);
}

fn settings(s: &mut Setup<'_>) -> gpui::WindowHandle<crate::app::settings_window::SettingsWindow> {
    s.cx.update(|_, cx| super::super::projects::open_projects_settings(false, cx));
    s.cx.run_until_parked();
    s.cx.update(|_, cx| crate::app::settings_window::settings_window(cx))
        .expect("Settings open")
}

#[gpui::test]
fn settings_projects_new_edit_delete_via_actions(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    let w = settings(&mut s);
    // The last edit run (the list fetched after it left out).
    let ran = |fake: &Fake| {
        fake.runs
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|r| r.name != "projects.ls")
            .cloned()
            .unwrap()
    };
    let str_param =
        |r: &fleet_proto::RunAction, k: &str| match r.params.get(k).and_then(|p| p.value.clone()) {
            Some(fleet_proto::param_value::Value::String(v)) => v,
            other => format!("{other:?}"),
        };

    // New.
    w.update(s.cx, |w, window, cx| {
        w.new_project(window, cx);
        w.set_project_fields("docs", "~/dev/docs", cx);
        w.save_project(cx);
    })
    .unwrap();
    s.cx.run_until_parked();
    let r = ran(&fake);
    assert_eq!(
        (r.name.as_str(), str_param(&r, "name").as_str()),
        ("projects.new", "docs")
    );
    assert!(w.read_with(s.cx, |w, _| w.projects.form.is_none()).unwrap());
    // Listed again after the edit.
    assert_eq!(
        fake.runs.lock().unwrap().last().unwrap().name,
        "projects.ls"
    );

    // A refusal is shown, and the form stays.
    fake.action_answers.lock().unwrap().insert(
        "projects.edit".into(),
        ActionResult {
            outcome: Some(Outcome::Refused(ActionRefused {
                reason: "/dev/fleetd is inside fleetd's folder".into(),
                ..Default::default()
            })),
        },
    );
    w.update(s.cx, |w, window, cx| {
        w.edit_project("rent", window, cx);
        w.save_project(cx);
    })
    .unwrap();
    s.cx.run_until_parked();
    let r = ran(&fake);
    assert_eq!(
        (r.name.as_str(), str_param(&r, "name").as_str()),
        ("projects.edit", "rent")
    );
    let (error, open) = w
        .read_with(s.cx, |w, _| {
            (w.projects.error.clone(), w.projects.form.is_some())
        })
        .unwrap();
    assert_eq!(
        error.as_deref(),
        Some("/dev/fleetd is inside fleetd's folder")
    );
    assert!(open);

    // A form error never reaches the daemon.
    let runs = fake.runs.lock().unwrap().len();
    w.update(s.cx, |w, _, cx| {
        w.set_project_fields("", "/x", cx);
        w.save_project(cx);
    })
    .unwrap();
    s.cx.run_until_parked();
    assert_eq!(fake.runs.lock().unwrap().len(), runs);
    assert_eq!(
        w.read_with(s.cx, |w, _| w.projects.error.clone())
            .unwrap()
            .as_deref(),
        Some("Enter a name")
    );

    // Delete asks first.
    w.update(s.cx, |w, _, cx| w.delete_project("fleetd", cx))
        .unwrap();
    s.cx.run_until_parked();
    assert_ne!(ran(&fake).name, "projects.delete");
    w.update(s.cx, |w, _, cx| w.delete_project("fleetd", cx))
        .unwrap();
    s.cx.run_until_parked();
    let deletes: Vec<_> = fake
        .runs
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.name == "projects.delete")
        .cloned()
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(str_param(&deletes[0], "name"), "fleetd");
    w.update(s.cx, |_, window, _| window.remove_window())
        .unwrap();
}

#[gpui::test]
fn a_daemon_without_projects_never_leaves_the_window_in_a_project(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = GuiState::default();
    let rent = crate::core::tabs::Tabs::single_at(PaneId(5));
    state.set_project_tabs(&Target::Local, Some("rent"), &rent);
    state.set_current_project(&Target::Local, Some("rent"));
    state.save(dir.path()).unwrap();
    // An old daemon: no actions at all.
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    // Until it is known, All is offered as the way out.
    assert!(s.app.read_with(s.cx, |a, _| a.offers_projects()));
    assert!(drawn(&mut s, "project-picker"));
    connect(&mut s);
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
    // The keyboard is in All's focused pane.
    let pane = focused(&mut s);
    let focused_view = s.cx.update(|window, cx| {
        let app = AppState::global(cx).unwrap();
        let view = app.read(cx).pane_view(pane).unwrap().clone();
        view.read(cx).focus_handle().is_focused(window)
    });
    assert!(focused_view);
    // rent's tabs stay saved for later.
    s.cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
    s.cx.run_until_parked();
    let saved = GuiState::load(dir.path());
    assert_eq!(
        saved.saved_project_tabs(&Target::Local, Some("rent")),
        Some(rent)
    );
}

#[gpui::test]
fn a_failed_list_falls_back_to_all_and_settings_says_why(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    fake.action_answers.lock().unwrap().remove("projects.ls");
    s.app.update(s.cx, |a, cx| a.fetch_projects(cx));
    s.cx.run_until_parked();
    assert_eq!(s.app.read_with(s.cx, |a, _| a.project().clone()), None);
    let error = s
        .app
        .read_with(s.cx, |a, _| a.projects_error().map(str::to_owned));
    assert_eq!(error.as_deref(), Some("no action projects.ls"));
    // Settings › Projects shows it instead of "Listing…" (it reads
    // `projects_error`); it opens and draws with it.
    let w = settings(&mut s);
    let section = w.read_with(s.cx, |w, _| w.section()).unwrap();
    assert_eq!(section, crate::core::settings::Section::Projects);
    w.update(s.cx, |_, window, _| window.remove_window())
        .unwrap();
}

#[gpui::test]
fn only_the_latest_list_is_taken(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    // An older list (rent missing) answers alongside a newer one.
    answer_ls(
        &fake,
        r#"{"projects":[{"name":"fleetd","folders":["/dev/fleetd"]}]}"#,
    );
    s.app.update(s.cx, |a, cx| a.fetch_projects(cx));
    answer_ls(&fake, LS);
    s.app.update(s.cx, |a, cx| a.fetch_projects(cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("rent")
    );
    assert_eq!(s.app.read_with(s.cx, |a, _| a.projects().len()), 2);
}

#[gpui::test]
fn a_spawn_request_from_another_project_names_its_asker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    *fake.pending.lock().unwrap() = vec![fleet_proto::PendingSpawn {
        id: 40,
        parent: 2,
        program: "claude".into(),
        cwd: "/dev/rent".into(),
        ..Default::default()
    }];
    list(&mut s, &fake, agents_in_projects());
    assert!(drawn(&mut s, "pending-spawn-40"));
    let askers = s.ws.read_with(s.cx, |w, _| w.drawn_askers.clone());
    assert_eq!(askers.len(), 1);
    assert!(askers[0].is_some(), "the asker (agent 2, in rent) is named");
}

/// Lands the focused pane's spawn as agent `id` and lists it with `rows`.
fn land(s: &mut Setup<'_>, fake: &Fake, id: u64, rows: Vec<AgentRow>) {
    let pane = focused(s);
    attach_model(fake, pane, id);
    s.ui.try_send(UiEvent::PaneChanged(pane)).unwrap();
    s.cx.run_until_parked();
    list(s, fake, rows);
}

fn stamps(fake: &Fake) -> Vec<(u64, String)> {
    fake.calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::SetLabels(id, set, _) => set
                .into_iter()
                .find(|(k, _)| k == "project")
                .map(|(_, v)| (id, v)),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_worktree_spawn_waits_for_its_git_facts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.app.update(s.cx, |a, _| a.stamp_later(30));
    // Listed in a worktree outside every folder, git facts not in yet:
    // waits (quiet and other lists in between).
    let mut rows = agents_in_projects();
    rows.push(row(30, "/tmp/fleetd-wt/fix", 30));
    for _ in 0..4 {
        list(&mut s, &fake, rows.clone());
        rows[0].last_line.push('.');
    }
    assert!(stamps(&fake).is_empty());
    let n = rows.len() - 1;
    rows[n].info.git = Some(fleet_proto::GitInfo {
        main_checkout: "/dev/fleetd".into(),
        ..Default::default()
    });
    list(&mut s, &fake, rows);
    assert_eq!(stamps(&fake), [(30, "fleetd".to_owned())]);
}

#[gpui::test]
fn a_restart_by_the_user_is_never_stamped(cx: &mut TestAppContext) {
    // A restart keeps the agent's labels as they are (ADR 0144): the user
    // may have removed `project` on purpose (ADR 0142), so its successor
    // is not stamped, even by a GUI on an older daemon.
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.app.update(s.cx, |a, _| a.restart(2));
    s.ui.try_send(UiEvent::AgentRemoved {
        agent_id: 2,
        replaced_by: Some(20),
    })
    .unwrap();
    s.cx.run_until_parked();
    let mut rows = agents_in_projects();
    rows[1] = row(20, "/dev/rent/web", 20);
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows);
    assert!(stamps(&fake).is_empty());
}

#[gpui::test]
fn a_restart_in_its_pane_is_never_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    let mut rows = agents_in_projects();
    rows[1] = ended(2, "/dev/rent/web", 2, AgentState::Exited);
    list(&mut s, &fake, rows.clone());
    click(&mut s, "tab-2");
    let pane = focused(&mut s);
    attach_model(&fake, pane, 2);
    fake.model(pane).lock().unwrap().on_exited(3);
    s.ui.try_send(UiEvent::PaneChanged(pane)).unwrap();
    s.cx.run_until_parked();
    s.cx.simulate_keystrokes("cmd-r");
    assert!(
        fake.calls()
            .iter()
            .any(|c| matches!(c, Call::RestartInPane { agent_id: 2, .. }))
    );
    s.ui.try_send(UiEvent::AgentRemoved {
        agent_id: 2,
        replaced_by: Some(20),
    })
    .unwrap();
    s.cx.run_until_parked();
    rows[1] = row(20, "/dev/rent/web", 20);
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows);
    assert!(stamps(&fake).is_empty());
}

/// [`LS`] from a daemon that stamps `project` at spawn (ADR 0144).
fn ls_stamping() -> String {
    LS.replacen("{\"projects\"", "{\"stamps_at_spawn\":true,\"projects\"", 1)
}

#[gpui::test]
fn a_spawn_on_a_daemon_that_stamps_is_not_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects_with(cx, &fake, dir.path(), &ls_stamping());
    s.app.update(s.cx, |a, _| a.stamp_later(30));
    let mut rows = agents_in_projects();
    rows.push(row(30, "/dev/fleetd", 30));
    list(&mut s, &fake, rows.clone());
    list(&mut s, &fake, rows);
    assert!(stamps(&fake).is_empty());
}

#[gpui::test]
fn a_spawn_asked_before_the_listing_on_a_daemon_that_stamps_is_not_stamped(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    with_projects(&fake, &ls_stamping());
    let mut s = setup(cx, &fake, dir.path());
    // Asked while the projects are not listed yet: kept until they are.
    s.app.update(s.cx, |a, _| a.stamp_later(30));
    let mut rows = agents_in_projects();
    rows.push(row(30, "/dev/fleetd", 30));
    list(&mut s, &fake, rows.clone());
    connect(&mut s);
    list(&mut s, &fake, rows);
    assert!(s.app.read_with(s.cx, |a, _| a.projects_listed()));
    assert!(stamps(&fake).is_empty());
}

#[gpui::test]
fn a_spawn_on_an_older_daemon_is_still_stamped(cx: &mut TestAppContext) {
    // No `stamps_at_spawn` in `projects.ls`: the GUI stamps after the
    // spawn, as the fallback (ADR 0144).
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.app.update(s.cx, |a, _| a.stamp_later(30));
    let mut rows = agents_in_projects();
    rows.push(row(30, "/dev/fleetd", 30));
    list(&mut s, &fake, rows);
    assert_eq!(stamps(&fake), [(30, "fleetd".to_owned())]);
}

#[gpui::test]
fn a_role_spawn_is_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    s.app
        .update(s.cx, |a, cx| {
            a.spawn_role(
                fleet_proto::SpawnRole {
                    name: "reviewer".into(),
                    cwd: "/dev/fleetd".into(),
                    ..Default::default()
                },
                cx,
            )
        })
        .unwrap();
    let mut rows = agents_in_projects();
    rows.push(row(31, "/dev/fleetd", 31));
    land(&mut s, &fake, 31, rows);
    assert_eq!(stamps(&fake), [(31, "fleetd".to_owned())]);
}

#[gpui::test]
fn a_duplicate_is_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let root = real_dir(dir.path(), "dev");
    let web = real_dir(dir.path(), "dev/rent/web");
    let mut s = setup_projects_with(cx, &fake, dir.path(), &under(&root, LS));
    let moved = || {
        let mut rows = agents_in_projects();
        for r in &mut rows {
            r.info.cwd = under(&root, &r.info.cwd);
        }
        rows
    };
    list(&mut s, &fake, moved());
    pick_row(&mut s, 2, RowMenuItem::Duplicate);
    assert!(s.ws.read_with(s.cx, |w, _| w.sheet().is_some()));
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(last_spawn(&fake).cwd, web);
    let mut rows = moved();
    rows.push(row(32, &web, 32));
    land(&mut s, &fake, 32, rows);
    assert_eq!(stamps(&fake), [(32, "rent".to_owned())]);
}

#[gpui::test]
fn a_new_worktree_spawn_is_stamped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    let result = ActionResult {
        outcome: Some(Outcome::Spawned(Box::new(fleet_proto::ActionSpawned {
            agent: Some(fleet_proto::AgentInfo {
                id: 33,
                ..Default::default()
            }),
            message: String::new(),
        }))),
    };
    s.ws.update_in(s.cx, |ws, window, cx| {
        ws.action_done(
            fleet_proto::RunAction::default(),
            "New Agent in Worktree".into(),
            super::super::workflow_ui::Origin::NewAgent,
            Ok(result),
            window,
            cx,
        )
    });
    s.cx.run_until_parked();
    let mut rows = agents_in_projects();
    let mut wt = row(33, "/tmp/rent-wt/fix", 33);
    wt.info.git = Some(fleet_proto::GitInfo {
        main_checkout: "/dev/rent".into(),
        ..Default::default()
    });
    rows.push(wt);
    list(&mut s, &fake, rows);
    assert_eq!(stamps(&fake), [(33, "rent".to_owned())]);
}

#[gpui::test]
fn parked_panes_follow_restarts_and_removals(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    // All shows agent 1 in pane 1; then rent is shown.
    s.app.update(s.cx, |a, cx| a.show_agent(1, cx));
    s.cx.run_until_parked();
    switch(&mut s, named_view("rent"));
    let parked = |s: &mut Setup<'_>| {
        s.app.read_with(s.cx, |a, _| {
            a.parked_tabs(&None).and_then(|t| t.agent(PaneId(1)))
        })
    };
    assert_eq!(parked(&mut s), Some(1));
    s.ui.try_send(UiEvent::AgentRemoved {
        agent_id: 1,
        replaced_by: Some(41),
    })
    .unwrap();
    s.cx.run_until_parked();
    assert_eq!(parked(&mut s), Some(41));
    assert!(fake.calls().contains(&Call::Attach(PaneId(1), 41)));
    s.ui.try_send(UiEvent::AgentRemoved {
        agent_id: 41,
        replaced_by: None,
    })
    .unwrap();
    s.cx.run_until_parked();
    assert_eq!(parked(&mut s), None);
    switch(&mut s, None);
    assert_eq!(shown(&mut s, PaneId(1)), None);
}

#[gpui::test]
fn a_reconnect_keeps_parked_views_and_lists_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    s.cx.simulate_keystrokes("cmd-d");
    let rent = panes(&mut s);
    switch(&mut s, named_view("fleetd"));
    let before = ls_runs(&fake);
    s.ui.try_send(UiEvent::Connection(ConnState::Disconnected {
        retry_in: Duration::from_secs(1),
    }))
    .unwrap();
    connect(&mut s);
    assert_eq!(ls_runs(&fake), before + 1);
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("fleetd")
    );
    switch(&mut s, named_view("rent"));
    assert_eq!(panes(&mut s), rent);
}

#[gpui::test]
fn a_rename_never_overwrites_tabs_under_the_new_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    let fleetd = panes(&mut s);
    switch(&mut s, named_view("rent"));
    s.cx.simulate_keystrokes("cmd-d");
    let rent = panes(&mut s);
    switch(&mut s, None);
    // "fleetd" renamed to "rent"'s name is refused: both keep their tabs.
    let moved = s
        .app
        .update(s.cx, |a, _| a.rename_project("fleetd", "rent"));
    assert!(!moved);
    switch(&mut s, named_view("rent"));
    assert_eq!(panes(&mut s), rent);
    switch(&mut s, named_view("fleetd"));
    assert_eq!(panes(&mut s), fleetd);
}

/// ADR 0165: a palette pick of another project's agent shows that
/// project, and the agent there; the shown project's tabs keep theirs.
#[gpui::test]
fn palette_pick_of_another_projects_agent_switches_the_view(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("fleetd"));
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_input("rent/web");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("rent")
    );
    let pane = focused(&mut s);
    assert_eq!(shown(&mut s, pane), Some(2));
    let in_fleetd = s.app.read_with(s.cx, |a, _| {
        a.parked_tabs(&named_view("fleetd"))
            .map(|t| t.panes().iter().any(|&p| t.agent(p) == Some(2)))
    });
    assert_eq!(in_fleetd, Some(false), "not put into fleetd's tabs");
}

/// ADR 0165: an agent already in its project's parked tabs is shown
/// there, not attached a second time.
#[gpui::test]
fn palette_pick_reveals_the_pane_in_the_agents_project(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup_projects(cx, &fake, dir.path());
    switch(&mut s, named_view("rent"));
    s.app.update(s.cx, |a, cx| a.show_agent(2, cx));
    let with_2 = focused(&mut s);
    attach_model(&fake, with_2, 2);
    s.cx.simulate_keystrokes("cmd-d");
    let rent_panes = panes(&mut s);
    switch(&mut s, named_view("fleetd"));
    let before = fake.calls().len();
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_input("rent/web");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.project().clone()),
        named_view("rent")
    );
    assert_eq!(panes(&mut s), rent_panes);
    assert_eq!(focused(&mut s), with_2);
    assert!(
        !fake.calls()[before..]
            .iter()
            .any(|c| matches!(c, Call::Attach(_, 2))),
        "{:?}",
        &fake.calls()[before..]
    );
}

/// ⌘⌥P while the palette is open opens the project picker.
#[gpui::test]
fn cmd_alt_p_over_the_palette_opens_the_project_picker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup_projects(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_keystrokes("cmd-alt-p");
    s.cx.run_until_parked();
    let picker =
        s.ws.read_with(s.cx, |w, _| w.palette().cloned())
            .expect("picker open");
    let titles: Vec<String> = picker.read_with(s.cx, |p, _| {
        p.picker().items().iter().map(|i| i.title.clone()).collect()
    });
    assert_eq!(
        titles,
        ["Switch to Project fleetd", "Switch to Project rent"]
    );
    // Again: closes it.
    s.cx.simulate_keystrokes("cmd-alt-p");
    s.cx.run_until_parked();
    assert!(s.ws.read_with(s.cx, |w, _| w.palette().is_none()));
}

/// The palette's agent rows name the project an agent is in by folder,
/// and match it.
#[gpui::test]
fn palette_rows_show_and_match_the_agents_project(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup_projects(cx, &fake, dir.path());
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_input("project=fleetd");
    s.cx.run_until_parked();
    let (key, detail) = s.ws.read_with(s.cx, |w, cx| {
        let p = w.palette().unwrap().read(cx).picker();
        let item = p.selected_item().unwrap();
        (item.key.clone(), item.detail.clone())
    });
    assert_eq!(key, "agent:1");
    assert!(detail.starts_with("fleetd · "), "{detail}");
}
