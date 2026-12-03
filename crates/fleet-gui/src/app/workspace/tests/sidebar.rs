use super::*;

fn groups_drawn(s: &mut Setup<'_>) -> Vec<String> {
    s.cx.run_until_parked();
    s.ws.read_with(s.cx, |w, _| {
        w.drawn_sidebar.iter().map(|(t, _)| t.clone()).collect()
    })
}

fn filter_text(s: &mut Setup<'_>) -> String {
    s.ws.read_with(s.cx, |w, cx| w.filter_field.read(cx).text().to_owned())
}

fn filter_focused(s: &mut Setup<'_>) -> bool {
    s.ws.update_in(s.cx, |w, window, cx| {
        w.filter_field.read(cx).focus_handle().is_focused(window)
    })
}

fn pane_focused(s: &mut Setup<'_>) -> bool {
    let pane = focused(s);
    s.ws.update_in(s.cx, |w, window, cx| {
        w.pane_focus_handle(pane, cx)
            .is_some_and(|h| h.is_focused(window))
    })
}

#[gpui::test]
fn cmd_shift_f_filters_by_name_cwd_and_labels_and_escape_clears(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let mut coder = project(row(2, "/srv/beta", 2), "beta");
    coder.info.labels.insert("role".into(), "coder".into());
    agents(
        &mut s,
        &fake,
        vec![project(row(1, "/srv/alpha", 1), "alpha"), coder],
    );
    assert_eq!(tabs_drawn(&mut s), [1, 2]);

    s.cx.simulate_keystrokes("cmd-alt-f");
    assert!(filter_focused(&mut s));
    s.cx.simulate_input("coder");
    assert_eq!(tabs_drawn(&mut s), [2]);
    assert!(drawn(&mut s, "tab-2"));
    assert_eq!(groups_drawn(&mut s), ["beta"]);

    s.ws.update(s.cx, |w, cx| {
        w.filter_field
            .update(cx, |f, cx| f.set_text("srv/alpha".into(), cx))
    });
    assert_eq!(tabs_drawn(&mut s), [1]);

    s.ws.update(s.cx, |w, cx| {
        w.filter_field
            .update(cx, |f, cx| f.set_text("nothing".into(), cx))
    });
    assert!(tabs_drawn(&mut s).is_empty());
    assert!(drawn(&mut s, "sidebar-no-match"));

    // Escape clears the text, then a second one gives the pane the keys.
    s.cx.simulate_keystrokes("escape");
    assert_eq!(filter_text(&mut s), "");
    assert_eq!(tabs_drawn(&mut s), [1, 2]);
    assert!(filter_focused(&mut s));
    s.cx.simulate_keystrokes("escape");
    assert!(pane_focused(&mut s));
}

#[gpui::test]
fn enter_in_the_filter_shows_the_first_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(1, "/a", 1), row(2, "/b", 2)]);
    s.cx.simulate_keystrokes("cmd-alt-f");
    s.cx.simulate_input("/b");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(fake.calls().last(), Some(&Call::Attach(PaneId(1), 2)));
    assert!(pane_focused(&mut s));
}

#[gpui::test]
fn typing_in_the_sidebar_goes_to_the_filter(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(1, "/a", 1), row(2, "/b", 2)]);
    // A click on the sidebar's empty space below the tabs.
    let tabs = s.cx.debug_bounds("sidebar").expect("sidebar drawn");
    let at = point(tabs.left() + gpui::px(20.), tabs.bottom() - gpui::px(10.));
    s.cx.simulate_click(at, Modifiers::none());
    s.cx.run_until_parked();
    assert!(!pane_focused(&mut s));
    s.cx.simulate_keystrokes("b");
    assert!(filter_focused(&mut s));
    assert_eq!(filter_text(&mut s), "b");
    assert_eq!(tabs_drawn(&mut s), [2]);
}

#[gpui::test]
fn status_filters_narrow_the_sidebar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let mut quiet = row(3, "/c", 3);
    quiet.last_line = "Continue? (y/n)".into();
    quiet.last_output_unix_ms = Some(1);
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/a", 1),
            ended(2, "/b", 2, AgentState::Exited),
            quiet,
        ],
    );
    let tabs = |s: &mut Setup<'_>| {
        let mut t = tabs_drawn(s);
        t.sort_unstable();
        t
    };
    assert_eq!(tabs(&mut s), [1, 2, 3]);
    click(&mut s, "status-filter-Exited");
    assert_eq!(tabs(&mut s), [2]);
    click(&mut s, "status-filter-Running");
    assert_eq!(tabs(&mut s), [1, 3]);
    click(&mut s, "status-filter-Needs you");
    assert_eq!(tabs(&mut s), [3]);
    click(&mut s, "status-filter-All");
    assert_eq!(tabs(&mut s), [1, 2, 3]);
}

#[gpui::test]
fn a_group_collapses_with_a_count_and_is_remembered(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            project(row(1, "/a", 1), "alpha"),
            project(row(2, "/a", 2), "alpha"),
            project(row(3, "/b", 3), "beta"),
        ],
    );
    assert!(!drawn(&mut s, "group-count-alpha"));
    click(&mut s, "group-alpha");
    assert_eq!(tabs_drawn(&mut s), [3]);
    assert_eq!(groups_drawn(&mut s), ["alpha", "beta"]);
    assert!(drawn(&mut s, "group-count-alpha"));
    let count = s.cx.debug_bounds("group-count-alpha-2");
    assert!(count.is_some(), "the count says 2");

    s.cx.executor().advance_clock(SAVE_DEBOUNCE);
    s.cx.run_until_parked();
    let saved = GuiState::load(dir.path()).collapsed_groups;
    assert_eq!(saved["local"].iter().collect::<Vec<_>>(), ["alpha"]);

    // Typing shows what matched inside it, without forgetting it.
    s.cx.simulate_keystrokes("cmd-alt-f");
    s.cx.simulate_input("/a");
    assert_eq!(tabs_drawn(&mut s), [2, 1]);
    s.cx.simulate_keystrokes("escape");
    assert_eq!(tabs_drawn(&mut s), [3]);

    click(&mut s, "group-alpha");
    assert_eq!(tabs_drawn(&mut s), [2, 1, 3]);
    assert!(
        s.app
            .read_with(s.cx, |a, _| a.collapsed_groups().is_empty())
    );
}

fn in_repo(mut r: AgentRow, repo: &str, worktree: &str, branch: &str) -> AgentRow {
    r.info.git = Some(fleet_proto::GitInfo {
        repo: repo.into(),
        worktree: worktree.into(),
        branch: branch.into(),
        detached: false,
        main_checkout: String::new(),
    });
    r
}

/// ADR 0085: the row and the pane header show the git checkout; the
/// sidebar groups by repository on request, remembered; the filter
/// matches the branch.
#[gpui::test]
fn rows_show_the_branch_and_group_by_repository(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            in_repo(row(1, "/src/fleetd", 1), "fleetd", "", "main"),
            in_repo(row(2, "/wt/issue-97", 2), "fleetd", "issue-97", "feat/git"),
            row(3, "/notes", 3),
        ],
    );
    assert!(drawn(&mut s, "tab-1-git-fleetd · main"));
    assert!(drawn(&mut s, "tab-2-git-issue-97 · feat/git"));
    // Not in a checkout: program and id, as before.
    assert!(drawn(&mut s, "tab-3-detail"));
    assert_eq!(
        groups_drawn(&mut s),
        ["/notes", "/src/fleetd", "/wt/issue-97"]
    );

    s.app.update(s.cx, |a, cx| a.show_agent(2, cx));
    assert!(drawn(&mut s, "pane-1-git-fleetd (issue-97) · feat/git"));

    s.ws.update(s.cx, |ws, cx| {
        ws.set_group_by(crate::core::sidebar::GroupBy::Repo, cx)
    });
    assert_eq!(groups_drawn(&mut s), ["/notes", "fleetd"]);
    assert_eq!(tabs_drawn(&mut s), [3, 2, 1]);
    s.cx.executor().advance_clock(SAVE_DEBOUNCE);
    s.cx.run_until_parked();
    assert_eq!(
        GuiState::load(dir.path()).sidebar_group_by,
        crate::core::sidebar::GroupBy::Repo
    );

    s.cx.simulate_keystrokes("cmd-alt-f");
    s.cx.simulate_input("feat/git");
    assert_eq!(tabs_drawn(&mut s), [2]);
}

/// #147: the sidebar borrows the app state rather than a per-frame copy,
/// so every title, status, bell and tab-mark change reaches the next
/// frame. Fails if any of them is read from a snapshot that is not
/// refreshed when it changes.
#[gpui::test]
fn each_frame_draws_the_current_titles_statuses_bells_and_marks(cx: &mut TestAppContext) {
    use super::super::DrawnRow;
    use crate::core::status::AgentStatus;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(1, "/w", 1), row(2, "/w", 2)]);
    s.app.update(s.cx, |a, cx| a.show_agent(1, cx));
    fake.model(PaneId(1))
        .lock()
        .unwrap()
        .on_attached(&AttachOk {
            agent_id: 1,
            cols: 80,
            rows: 24,
            ..Default::default()
        });
    s.cx.run_until_parked();
    let drawn = |s: &mut Setup<'_>, id: u64| -> DrawnRow {
        s.cx.run_until_parked();
        s.ws.read_with(s.cx, |w, _| {
            w.drawn_rows.iter().find(|r| r.id == id).cloned().unwrap()
        })
    };
    let output = |s: &mut Setup<'_>, bytes: &[u8]| {
        fake.model(PaneId(1)).lock().unwrap().on_output(bytes);
        s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
        s.cx.run_until_parked();
    };
    let before = drawn(&mut s, 1);
    assert_eq!(before.mark, TabMark::Focused);
    assert_eq!(before.status, Some(AgentStatus::Idle));
    assert!(!before.bell);
    assert_eq!(drawn(&mut s, 2).mark, TabMark::None);

    // A title set after a frame shows on the next one, and so does its
    // replacement.
    output(&mut s, b"\x1b]2;building\x07");
    assert_eq!(drawn(&mut s, 1).title, "building");
    output(&mut s, b"\x1b]2;testing\x07");
    assert_eq!(drawn(&mut s, 1).title, "testing");

    // A bell away from the window marks the row and its status; seeing
    // the pane clears both.
    s.app.update(s.cx, |a, cx| a.set_window_active(false, cx));
    output(&mut s, b"ding\x07");
    let rang = drawn(&mut s, 1);
    assert!(rang.bell);
    assert_eq!(rang.status, Some(AgentStatus::NeedsYou));
    s.app.update(s.cx, |a, cx| a.set_window_active(true, cx));
    let seen = drawn(&mut s, 1);
    assert!(!seen.bell);
    assert_eq!(seen.status, Some(AgentStatus::Idle));

    // Showing the other agent moves the tab marks.
    s.app.update(s.cx, |a, cx| a.show_agent(2, cx));
    assert_eq!(drawn(&mut s, 2).mark, TabMark::Focused);
    assert_eq!(drawn(&mut s, 1).mark, TabMark::None);

    // An AgentsChanged rename (the name wins over the title) reaches the
    // rows too.
    let mut renamed = row(1, "/w", 1);
    renamed
        .info
        .labels
        .insert(fleet_client::names::NAME_LABEL.into(), "renamed".into());
    agents(&mut s, &fake, vec![renamed, row(2, "/w", 2)]);
    assert_eq!(drawn(&mut s, 1).title, "renamed");
    assert_eq!(
        s.ws.read_with(s.cx, |w, _| w.drawn_rows.len()),
        2,
        "one drawn row per agent"
    );
}

/// The palette's and the View menu's sidebar commands (#230): group by,
/// the status filter, and every group collapsed or expanded.
#[gpui::test]
fn sidebar_commands_group_filter_and_fold(cx: &mut TestAppContext) {
    use crate::app::keymap::{
        CollapseAllGroups, ExpandAllGroups, GroupByFolder, GroupByRepo, ShowAll, ShowExited,
        ShowNeedsYou, ShowRunning,
    };
    use crate::core::sidebar::{GroupBy, StatusFilter};
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let mut quiet = project(row(3, "/b", 3), "beta");
    quiet.last_line = "Continue? (y/n)".into();
    quiet.last_output_unix_ms = Some(1);
    agents(
        &mut s,
        &fake,
        vec![
            project(row(1, "/a", 1), "alpha"),
            project(ended(2, "/a", 2, AgentState::Exited), "alpha"),
            quiet,
        ],
    );
    let state = |s: &mut Setup<'_>| s.ws.read_with(s.cx, |w, cx| w.palette_state(cx));
    let sorted = |s: &mut Setup<'_>| {
        let mut t = tabs_drawn(s);
        t.sort_unstable();
        t
    };
    assert_eq!(
        (
            state(&mut s).expanded_groups,
            state(&mut s).collapsed_groups
        ),
        (2, 0)
    );

    s.cx.dispatch_action(CollapseAllGroups);
    assert_eq!(sorted(&mut s), Vec::<u64>::new());
    assert_eq!(
        (
            state(&mut s).expanded_groups,
            state(&mut s).collapsed_groups
        ),
        (0, 2)
    );
    s.cx.dispatch_action(ExpandAllGroups);
    assert_eq!(sorted(&mut s), [1, 2, 3]);
    assert!(
        s.app
            .read_with(s.cx, |a, _| a.collapsed_groups().is_empty())
    );
    // One collapsed by hand: Collapse All folds the other.
    click(&mut s, "group-alpha");
    assert_eq!(
        (
            state(&mut s).expanded_groups,
            state(&mut s).collapsed_groups
        ),
        (1, 1)
    );
    s.cx.dispatch_action(CollapseAllGroups);
    assert_eq!(sorted(&mut s), Vec::<u64>::new());
    s.cx.dispatch_action(ExpandAllGroups);

    s.cx.dispatch_action(ShowExited);
    assert_eq!(sorted(&mut s), [2]);
    assert_eq!(state(&mut s).status_filter, StatusFilter::Exited);
    s.cx.dispatch_action(ShowRunning);
    assert_eq!(sorted(&mut s), [1, 3]);
    s.cx.dispatch_action(ShowNeedsYou);
    assert_eq!(sorted(&mut s), [3]);
    s.cx.dispatch_action(ShowAll);
    assert_eq!(sorted(&mut s), [1, 2, 3]);

    s.cx.dispatch_action(GroupByRepo);
    assert_eq!(s.app.read_with(s.cx, |a, _| a.group_by()), GroupBy::Repo);
    assert_eq!(state(&mut s).group_by, GroupBy::Repo);
    s.cx.dispatch_action(GroupByFolder);
    assert_eq!(s.app.read_with(s.cx, |a, _| a.group_by()), GroupBy::Folder);
}

/// Arrow keys in the list (#228, ADR 0172). Three agents of one group,
/// drawn newest first: 3, 2, 1.
fn three_rows(s: &mut Setup<'_>, fake: &Fake) {
    agents(
        s,
        fake,
        vec![row(1, "/w", 1), row(2, "/w", 2), row(3, "/w", 3)],
    );
    assert_eq!(tabs_drawn(s), [3, 2, 1]);
}

/// A click on the sidebar's empty space below the tabs.
fn click_empty_sidebar(s: &mut Setup<'_>) {
    s.cx.run_until_parked();
    let tabs = s.cx.debug_bounds("sidebar").expect("sidebar drawn");
    let at = point(tabs.left() + gpui::px(20.), tabs.bottom() - gpui::px(10.));
    s.cx.simulate_click(at, Modifiers::none());
    s.cx.run_until_parked();
}

fn keys(s: &mut Setup<'_>, keys: &str) {
    s.cx.simulate_keystrokes(keys);
    s.cx.run_until_parked();
}

fn cursor(s: &mut Setup<'_>) -> Option<u64> {
    s.ws.read_with(s.cx, |w, _| w.row_selection().anchor())
}

fn picked(s: &mut Setup<'_>) -> Vec<u64> {
    s.ws.read_with(s.cx, |w, _| w.row_selection().ids().to_vec())
}

fn shown(s: &mut Setup<'_>) -> Option<u64> {
    s.app.read_with(s.cx, |a, _| a.layout().agent(a.focused()))
}

#[gpui::test]
fn down_from_the_filter_focuses_the_first_row_and_down_down_return_shows_the_third(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    three_rows(&mut s, &fake);
    keys(&mut s, "cmd-alt-f");
    assert!(!drawn(&mut s, "tab-3-focus"));
    keys(&mut s, "down");
    assert!(!filter_focused(&mut s));
    assert_eq!(cursor(&mut s), Some(3));
    assert!(drawn(&mut s, "tab-3-focus"));

    keys(&mut s, "down down");
    assert_eq!(cursor(&mut s), Some(1));
    assert!(drawn(&mut s, "tab-1-focus"));
    assert_eq!(shown(&mut s), None, "moving shows nothing");
    keys(&mut s, "enter");
    assert_eq!(shown(&mut s), Some(1));
    assert!(pane_focused(&mut s));
}

#[gpui::test]
fn down_from_the_filter_goes_to_the_first_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(1, "/a", 1), row(2, "/b", 2)]);
    keys(&mut s, "cmd-alt-f");
    s.cx.simulate_input("/b");
    keys(&mut s, "down");
    assert_eq!(cursor(&mut s), Some(2));
    assert_eq!(filter_text(&mut s), "/b");
}

#[gpui::test]
fn arrows_start_at_the_shown_agent_and_space_peeks_without_a_click(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    three_rows(&mut s, &fake);
    s.ws.update_in(s.cx, |w, window, cx| w.show_agent(2, window, cx));
    click_empty_sidebar(&mut s);
    keys(&mut s, "down");
    assert_eq!(cursor(&mut s), Some(1));
    keys(&mut s, "up up up");
    assert_eq!(cursor(&mut s), Some(3), "stops at the top");
    keys(&mut s, "space");
    assert!(s.ws.read_with(s.cx, |w, _| w.peek().is_some()));
}

#[gpui::test]
fn shift_arrows_extend_and_shrink_the_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    three_rows(&mut s, &fake);
    click_empty_sidebar(&mut s);
    keys(&mut s, "down shift-down shift-down");
    assert_eq!(picked(&mut s), [3, 2, 1]);
    keys(&mut s, "shift-up");
    assert_eq!(picked(&mut s), [3, 2]);
    keys(&mut s, "down");
    assert_eq!(picked(&mut s), [] as [u64; 0]);
    assert_eq!(cursor(&mut s), Some(1));
}

#[gpui::test]
fn down_skips_a_collapsed_group(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            project(row(1, "/a", 1), "alpha"),
            project(row(2, "/b", 2), "beta"),
            project(row(3, "/c", 3), "gamma"),
        ],
    );
    click(&mut s, "group-beta");
    click_empty_sidebar(&mut s);
    keys(&mut s, "down down");
    assert_eq!(cursor(&mut s), Some(3));
}

#[gpui::test]
fn left_closes_a_group_and_right_opens_it_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            project(row(1, "/a", 1), "alpha"),
            project(row(2, "/b", 2), "beta"),
            project(row(3, "/c", 3), "gamma"),
        ],
    );
    click_empty_sidebar(&mut s);
    keys(&mut s, "down down left");
    assert_eq!(tabs_drawn(&mut s), [1, 3]);
    assert!(drawn(&mut s, "group-beta-focus"), "the header has the ring");
    // Return has no row to show.
    keys(&mut s, "enter");
    assert_eq!(shown(&mut s), None);
    keys(&mut s, "right");
    assert_eq!(tabs_drawn(&mut s), [1, 2, 3]);
    assert_eq!(cursor(&mut s), Some(2));
    // From a closed group, the arrows go to its neighbours.
    keys(&mut s, "left down");
    assert_eq!(cursor(&mut s), Some(3));
    keys(&mut s, "up");
    assert_eq!(cursor(&mut s), Some(1));
}

#[gpui::test]
fn right_expands_a_collapsed_parent_and_left_closes_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    // More than three children: the parent starts collapsed (ADR 0074).
    let mut rows = vec![row(1, "/w", 100)];
    for id in 2..=5 {
        let mut child = row(id, "/w", id as i64);
        child.info.labels.insert("fleet.parent".into(), "1".into());
        rows.push(child);
    }
    agents(&mut s, &fake, rows);
    assert_eq!(tabs_drawn(&mut s), [1]);
    click_empty_sidebar(&mut s);
    keys(&mut s, "down right");
    assert_eq!(tabs_drawn(&mut s), [1, 2, 3, 4, 5]);
    // ← on a child goes to its parent, then closes it.
    keys(&mut s, "down down left");
    assert_eq!(cursor(&mut s), Some(1));
    keys(&mut s, "left");
    assert_eq!(tabs_drawn(&mut s), [1]);
}

#[gpui::test]
fn the_list_scrolls_to_keep_the_anchor_row_in_view(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        (1..=60).map(|id| row(id, "/w", id as i64)).collect(),
    );
    keys(&mut s, "cmd-alt-f down");
    let in_view = |s: &mut Setup<'_>, tab: &'static str| {
        // The scroll lands in the frame after the move's.
        s.cx.run_until_parked();
        let list = s.cx.debug_bounds("sidebar").unwrap();
        let row = s.cx.debug_bounds(tab).unwrap();
        row.top() >= list.top() && row.bottom() <= list.bottom()
    };
    assert!(!in_view(&mut s, "tab-1"));
    keys(&mut s, &vec!["down"; 59].join(" "));
    assert!(in_view(&mut s, "tab-1"));
    keys(&mut s, &vec!["up"; 59].join(" "));
    assert!(in_view(&mut s, "tab-60"));
}

/// The issue's tree (#318): supervisor 1, task agents 10, 20 and 30, two
/// helpers each; helper 22 failed.
fn macro_tree() -> Vec<AgentRow> {
    let child = |id: u64, parent: u64| {
        let mut r = row(id, "/w", id as i64);
        r.info
            .labels
            .insert("fleet.parent".into(), parent.to_string());
        r
    };
    let mut rows = vec![row(1, "/w", 1)];
    for t in [10, 20, 30] {
        rows.extend([child(t, 1), child(t + 1, t), child(t + 2, t)]);
    }
    let failed = rows.iter_mut().find(|r| r.info.id == 22).unwrap();
    failed.info.set_state(fleet_proto::AgentState::Exited);
    failed.info.exit_code = Some(2);
    rows
}

#[gpui::test]
fn helpers_fold_under_their_task_with_guides_and_a_bubbled_status(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, macro_tree());
    // Helpers start folded; the failed one shows on its task agent.
    assert_eq!(tabs_drawn(&mut s), [1, 10, 20, 30]);
    assert!(drawn(&mut s, "disclose-20-Failed"));
    assert!(!drawn(&mut s, "disclose-10-Failed"));
    // Each task agent hangs off the supervisor's guide.
    assert!(drawn(&mut s, "tab-10-elbow"));
    assert!(!drawn(&mut s, "tab-1-elbow"), "a root has none");

    click(&mut s, "disclose-10");
    assert_eq!(tabs_drawn(&mut s), [1, 10, 11, 12, 20, 30]);
    // A helper's row is one compact line; a task agent's keeps its detail.
    assert!(drawn(&mut s, "tab-11-elbow"));
    assert!(!drawn(&mut s, "tab-11-detail"));
    assert!(drawn(&mut s, "tab-10-detail"));
    let helper = s.cx.debug_bounds("tab-11").unwrap();
    let task = s.cx.debug_bounds("tab-10").unwrap();
    assert!(helper.size.height < task.size.height);

    // The choice is saved for the target, across launches.
    s.cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
    s.cx.run_until_parked();
    let saved = GuiState::load(dir.path());
    assert!(saved.tree_disclosure["local"].open.contains(&10));

    // → opens a folded task agent, ← folds it again.
    click_empty_sidebar(&mut s);
    keys(&mut s, "down");
    while cursor(&mut s) != Some(30) {
        keys(&mut s, "down");
    }
    keys(&mut s, "right");
    assert_eq!(tabs_drawn(&mut s), [1, 10, 11, 12, 20, 30, 31, 32]);
    keys(&mut s, "left");
    assert_eq!(tabs_drawn(&mut s), [1, 10, 11, 12, 20, 30]);
}

#[gpui::test]
fn an_exited_helpers_name_keeps_its_width_beside_the_role_chip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let helper = |id: u64, name: &str, code: Option<i32>| {
        let role = [("fleet.role", "reviewer")];
        let mut r = named(id, name, &role);
        r.info.labels.insert("fleet.parent".into(), "2".into());
        if let Some(code) = code {
            r.info.state = AgentState::Exited.into();
            r.info.exit_code = Some(code);
        }
        r
    };
    agents(
        &mut s,
        &fake,
        vec![
            named(1, "boss", &[]),
            named(2, "task", &[("fleet.parent", "1")]),
            helper(3, "aa", Some(2)),
            helper(4, "bb", None),
        ],
    );
    click(&mut s, "disclose-2");
    let width = |s: &mut Setup<'_>, sel: &'static str| s.cx.debug_bounds(sel).unwrap().size.width;
    // The exited row reserves more room for its buttons: the role chip
    // gives way, not the name.
    assert_eq!(width(&mut s, "tab-3-name"), width(&mut s, "tab-4-name"));
}
