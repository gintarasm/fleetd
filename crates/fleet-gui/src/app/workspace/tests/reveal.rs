//! Showing an agent that is already on screen (ADR 0165): the palette,
//! ⌃Tab, Search All and the sidebar select the tab and pane showing it
//! instead of attaching it again in the focused pane. And the tab strip's
//! labels (ADR 0166).

use super::*;

/// Agent 1 in tab 1's pane, then a second tab whose pane shows agent 2
/// (focused). Returns tab 1's pane and tab 2's.
fn one_per_tab(s: &mut Setup<'_>, fake: &Fake) -> (PaneId, PaneId) {
    agents(
        s,
        fake,
        vec![named(1, "rust-fox", &[]), named(2, "tidy-owl", &[])],
    );
    let first = focused(s);
    s.ws.update_in(s.cx, |w, window, cx| w.show_agent(1, window, cx));
    attach_model(fake, first, 1);
    s.cx.simulate_keystrokes("cmd-alt-t");
    let second = focused(s);
    assert_ne!(first, second);
    s.ws.update_in(s.cx, |w, window, cx| w.show_agent(2, window, cx));
    attach_model(fake, second, 2);
    s.cx.run_until_parked();
    (first, second)
}

fn active_tab(s: &mut Setup<'_>) -> usize {
    s.app.read_with(s.cx, |a, _| a.tabs().active())
}

fn all_panes(s: &mut Setup<'_>) -> usize {
    s.app.read_with(s.cx, |a, _| a.tabs().panes().len())
}

fn attaches_since(fake: &Fake, before: usize) -> Vec<(PaneId, u64)> {
    fake.calls()[before..]
        .iter()
        .filter_map(|c| match c {
            Call::Attach(p, a) => Some((*p, *a)),
            _ => None,
        })
        .collect()
}

/// After a reveal of agent 1: tab 1 and its pane are shown and focused,
/// the pane count is unchanged and nothing attached.
fn assert_revealed(s: &mut Setup<'_>, fake: &Fake, first: PaneId, second: PaneId, before: usize) {
    assert_eq!(active_tab(s), 0, "agent 1's tab is selected");
    assert_eq!(focused(s), first);
    assert_eq!(all_panes(s), 2, "pane count unchanged");
    let other = s.app.read_with(s.cx, |a, _| a.tabs().agent(second));
    assert_eq!(other, Some(2), "the other pane keeps its agent");
    assert_eq!(attaches_since(fake, before), [], "nothing attached again");
}

#[gpui::test]
fn palette_pick_of_an_agent_in_another_tab_selects_that_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let (first, second) = one_per_tab(&mut s, &fake);
    let before = fake.calls().len();
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_input("rust-fox");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_revealed(&mut s, &fake, first, second, before);
}

#[gpui::test]
fn switcher_pick_of_an_agent_in_another_tab_selects_that_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let (first, second) = one_per_tab(&mut s, &fake);
    let before = fake.calls().len();
    s.ws.update_in(s.cx, |w, window, cx| w.switch_agent(false, window, cx));
    let view = s.ws.read_with(s.cx, |w, _| w.switcher().cloned()).unwrap();
    view.update(s.cx, |v, cx| {
        let p = v.picker();
        let row = p
            .ranked()
            .iter()
            .position(|r| p.items()[r.item].key == "agent:1")
            .unwrap();
        v.select(row, cx);
        v.confirm(cx);
    });
    s.cx.run_until_parked();
    assert_revealed(&mut s, &fake, first, second, before);
}

#[gpui::test]
fn sidebar_click_of_an_agent_in_another_tab_selects_that_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let (first, second) = one_per_tab(&mut s, &fake);
    let before = fake.calls().len();
    s.ws.update_in(s.cx, |w, window, cx| {
        w.row_click(1, false, false, window, cx)
    });
    s.cx.run_until_parked();
    assert_revealed(&mut s, &fake, first, second, before);
}

#[gpui::test]
fn search_all_hit_finds_in_the_pane_already_showing_the_agent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let (first, second) = one_per_tab(&mut s, &fake);
    let lines: Vec<bytes::Bytes> = ["error 0", "x", "error 2"]
        .iter()
        .map(|l| bytes::Bytes::from(l.as_bytes().to_vec()))
        .collect();
    fake.model(first).lock().unwrap().on_attached(&AttachOk {
        agent_id: 1,
        cols: 80,
        rows: 24,
        primary: true,
        history_tail: lines,
        ..Default::default()
    });
    *fake.search_hits.lock().unwrap() = vec![fleet_proto::SearchHit {
        agent_id: 1,
        line: 2,
        text: "error 2".into(),
    }];
    let before = fake.calls().len();
    s.cx.simulate_keystrokes("cmd-shift-f");
    s.cx.simulate_input("error");
    s.cx.executor()
        .advance_clock(crate::core::search_all::DEBOUNCE);
    s.cx.run_until_parked();
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_revealed(&mut s, &fake, first, second, before);
    let view = s
        .app
        .read_with(s.cx, |a, _| a.pane_view(first).cloned())
        .unwrap();
    view.update(s.cx, |_, cx| cx.notify());
    s.cx.run_until_parked();
    let label = view.read_with(s.cx, |v, _| v.find_label());
    assert_eq!(label.as_deref(), Some("2 of 2"), "found on line 2 there");
}

#[gpui::test]
fn picking_an_agent_shown_nowhere_still_uses_the_focused_pane(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let (_, second) = one_per_tab(&mut s, &fake);
    agents(
        &mut s,
        &fake,
        vec![
            named(1, "rust-fox", &[]),
            named(2, "tidy-owl", &[]),
            named(3, "calm-elk", &[]),
        ],
    );
    s.cx.simulate_keystrokes("cmd-p");
    s.cx.simulate_input("calm-elk");
    s.cx.simulate_keystrokes("enter");
    s.cx.run_until_parked();
    assert_eq!(active_tab(&mut s), 1);
    assert_eq!(focused(&mut s), second);
    assert_eq!(shown(&mut s, second), Some(3));
}

#[gpui::test]
fn tab_labels_use_the_agents_name_else_its_program(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![row(1, "/w", 1), named(2, "rust-fox", &[])],
    );
    s.ws.update_in(s.cx, |w, window, cx| w.show_agent(1, window, cx));
    s.cx.simulate_keystrokes("cmd-alt-t");
    s.ws.update_in(s.cx, |w, window, cx| w.show_agent(2, window, cx));
    s.cx.run_until_parked();
    let labels = s.ws.read_with(s.cx, |w, cx| w.tab_labels(cx));
    assert_eq!(labels, ["1 sh", "2 rust-fox"]);
}
