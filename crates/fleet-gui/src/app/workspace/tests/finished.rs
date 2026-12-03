//! Finished agents (issue #317, ADR 0194).

use super::*;
use crate::app::app_state::CLOSE_GRACE;
use crate::core::sidebar::StatusFilter;

fn child(id: u64, parent: u64) -> AgentRow {
    let mut r = row(id, "/w", id as i64);
    r.info
        .labels
        .insert("fleet.parent".into(), parent.to_string());
    r
}

/// `r` reported done with `note` and was stopped (code 1, ADR 0175).
fn finished(mut r: AgentRow, note: &str) -> AgentRow {
    r.info.reported = Some(fleet_proto::Reported {
        state: fleet_proto::ReportedState::ReportedDone.into(),
        message: note.into(),
        at_unix_ms: now_ms(),
        question: None,
    });
    r.info.set_state(AgentState::Exited);
    r.info.exit_code = Some(1);
    r.info.exited_unix_ms = Some(now_ms());
    r
}

fn failed(mut r: AgentRow) -> AgentRow {
    r.info.set_state(AgentState::Exited);
    r.info.exit_code = Some(2);
    r.info.exited_unix_ms = Some(now_ms());
    r
}

fn exit_ids(s: &mut Setup<'_>) -> Vec<u64> {
    s.app
        .read_with(s.cx, |a, _| a.exit_toasts().map(|n| n.agent_id).collect())
}

#[gpui::test]
fn finished_agents_fold_into_the_list_and_failures_stay_until_dismissed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/w", 1),
            finished(child(2, 1), "PR: https://github.com/o/r/pull/7"),
            failed(child(3, 1)),
        ],
    );
    // The clean finish leaves the tree; the failure stays, badged.
    assert_eq!(tabs_drawn(&mut s), [1, 3]);
    assert!(drawn(&mut s, "finished-/w"));
    assert!(!drawn(&mut s, "finished-2"), "the list starts closed");
    assert!(drawn(&mut s, "tab-3-dismiss"));
    assert!(!drawn(&mut s, "tab-1-dismiss"));

    click(&mut s, "finished-/w");
    assert!(drawn(&mut s, "finished-owner-1"));
    assert!(drawn(&mut s, "finished-2-✓"));
    assert!(drawn(&mut s, "finished-2-link"));
    // The open list is saved for the target.
    s.cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
    s.cx.run_until_parked();
    assert!(GuiState::load(dir.path()).finished_open["local"].contains("/w"));

    // Dismissed, the failure folds too.
    s.app.update(s.cx, |a, cx| a.dismiss_finished(3, cx));
    assert_eq!(tabs_drawn(&mut s), [1]);
    assert!(drawn(&mut s, "finished-3-✕"));

    // A filter shows every agent in the tree again.
    s.ws.update(s.cx, |w, cx| w.set_status_filter(StatusFilter::Exited, cx));
    assert_eq!(tabs_drawn(&mut s), [1, 2, 3]);
}

#[gpui::test]
fn folding_turned_off_keeps_every_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let config = GuiConfig {
        fold_finished: false,
        ..GuiConfig::default()
    };
    let mut s = setup_with(cx, &fake, dir.path(), config);
    agents(
        &mut s,
        &fake,
        vec![row(1, "/w", 1), finished(child(2, 1), "")],
    );
    assert_eq!(tabs_drawn(&mut s), [1, 2]);
    assert!(!drawn(&mut s, "finished-/w"));
}

#[gpui::test]
fn a_clean_finish_is_quiet_and_its_pane_closes_after_the_grace(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let running = vec![row(1, "/w", 1), child(2, 1), child(3, 1), child(4, 1)];
    listed(&mut s, &fake, running);
    // 1 in the focused pane, 2 and 3 in splits; 4 is shown nowhere.
    let first =
        s.ws.update_in(s.cx, |w, window, cx| w.bench_open(1, &[2, 3], window, cx));
    s.cx.run_until_parked();
    let pane_of = |s: &mut Setup<'_>, id: u64| {
        s.app.read_with(s.cx, |a, _| {
            a.layout()
                .panes()
                .into_iter()
                .find(|p| a.layout().agent(*p) == Some(id))
        })
    };
    assert!(pane_of(&mut s, 2).is_some());
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/w", 1),
            finished(child(2, 1), ""),
            failed(child(3, 1)),
            child(4, 1),
        ],
    );
    // Quiet: only the failure toasts.
    assert_eq!(exit_ids(&mut s), [3]);
    // The pane waits out the grace, then closes; the failure's stays.
    assert!(pane_of(&mut s, 2).is_some());
    s.cx.executor().advance_clock(CLOSE_GRACE * 2);
    s.cx.run_until_parked();
    assert!(pane_of(&mut s, 2).is_none());
    assert!(pane_of(&mut s, 3).is_some());
    assert_eq!(focused(&mut s), first, "the focus stays");
    // ⌘⇧T brings it back.
    s.cx.simulate_keystrokes("cmd-shift-t");
    s.cx.run_until_parked();
    assert!(pane_of(&mut s, 2).is_some());
}

#[gpui::test]
fn the_focused_pane_of_a_finished_agent_stays(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(1, "/w", 1), child(2, 1)]);
    s.ws.update_in(s.cx, |w, window, cx| w.bench_open(2, &[], window, cx));
    agents(
        &mut s,
        &fake,
        vec![row(1, "/w", 1), finished(child(2, 1), "")],
    );
    s.cx.executor().advance_clock(CLOSE_GRACE * 2);
    s.cx.run_until_parked();
    let shown = s.app.read_with(s.cx, |a, _| a.layout().agent(a.focused()));
    assert_eq!(shown, Some(2), "the user is looking at it");
}

#[gpui::test]
fn the_graph_counts_finished_children_on_their_parent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/w", 1),
            finished(child(2, 1), ""),
            finished(child(3, 1), ""),
            child(4, 1),
        ],
    );
    s.cx.simulate_keystrokes("cmd-shift-g");
    s.cx.run_until_parked();
    assert!(drawn(&mut s, "graph-card-1-finished"));
    assert!(drawn(&mut s, "graph-card-4"));
    assert!(!drawn(&mut s, "graph-card-2"));
}

fn in_dir(mut r: AgentRow, cwd: &str) -> AgentRow {
    r.info.cwd = cwd.into();
    r
}

fn groups_drawn(s: &mut Setup<'_>) -> Vec<String> {
    s.cx.run_until_parked();
    s.ws.read_with(s.cx, |w, _| {
        w.drawn_sidebar.iter().map(|(t, _)| t.clone()).collect()
    })
}

#[gpui::test]
fn a_worktree_childs_finish_is_listed_under_its_supervisors_group(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/w", 1),
            // A task in its own worktree (another sidebar group), done.
            finished(
                in_dir(child(2, 1), "/wt/a"),
                "PR: https://github.com/o/r/pull/2",
            ),
            // A done task whose helper still runs in another group: it stays.
            finished(child(5, 1), ""),
            in_dir(child(6, 5), "/wt/b"),
        ],
    );
    assert_eq!(tabs_drawn(&mut s), [1, 5, 6]);
    assert_eq!(groups_drawn(&mut s), ["/w", "/wt/b"], "/wt/a folded away");
    click(&mut s, "finished-/w");
    assert!(drawn(&mut s, "finished-owner-1"));
    assert!(drawn(&mut s, "finished-2-link"));
}

#[gpui::test]
fn arrows_from_a_folded_agent_step_from_under_its_owner(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![row(1, "/w", 3), child(2, 1), child(3, 1), row(9, "/w", 1)],
    );
    // The focused pane shows 2, which then finishes and folds.
    s.ws.update_in(s.cx, |w, window, cx| w.bench_open(2, &[], window, cx));
    agents(
        &mut s,
        &fake,
        vec![
            row(1, "/w", 3),
            finished(child(2, 1), ""),
            child(3, 1),
            row(9, "/w", 1),
        ],
    );
    assert_eq!(tabs_drawn(&mut s), [1, 3, 9]);
    // The list gets the keyboard (a click on its empty part).
    let tabs = s.cx.debug_bounds("sidebar").expect("sidebar drawn");
    let at = point(tabs.left() + gpui::px(20.), tabs.bottom() - gpui::px(10.));
    s.cx.simulate_click(at, Modifiers::none());
    s.cx.simulate_keystrokes("down");
    s.cx.run_until_parked();
    let anchor = s.ws.read_with(s.cx, |w, _| w.row_selection().anchor());
    assert_eq!(
        anchor,
        Some(3),
        "from 2's place under 1, not the list's top"
    );
}
