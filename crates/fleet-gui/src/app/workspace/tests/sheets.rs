use super::*;

/// Rows show their labels as chips (not the name, project or
/// `fleet.*`), and the pane header the name with `program · id`.
#[gpui::test]
fn rows_and_headers_show_names_and_chips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let labels = [
        ("role", "reviewer"),
        ("project", "p"),
        ("fleet.parent", "2"),
    ];
    agents(
        &mut s,
        &fake,
        vec![named(1, "lto-falcon", &labels), row(2, "/w", 2)],
    );
    assert!(s.cx.debug_bounds("tab-1-name").is_some());
    assert!(s.cx.debug_bounds("tab-1-detail").is_some());
    assert!(s.cx.debug_bounds("tab-1-chip-role").is_some());
    for hidden in [
        "tab-1-chip-name",
        "tab-1-chip-project",
        "tab-1-chip-fleet.parent",
    ] {
        assert!(s.cx.debug_bounds(hidden).is_none(), "{hidden}");
    }
    assert!(s.cx.debug_bounds("tab-2-chip-role").is_none());
    click(&mut s, "tab-1");
    attach_model(&fake, PaneId(1), 1);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    let chrome = s.app.read_with(s.cx, |a, cx| {
        a.pane_view(PaneId(1)).unwrap().read(cx).chrome.clone()
    });
    assert_eq!(chrome.name.as_deref(), Some("lto-falcon"));
    assert_eq!(chrome.agent, Some(1));
    assert!(s.cx.debug_bounds("pane-1-name").is_some());
    assert!(s.cx.debug_bounds("pane-1-detail").is_some());
}

/// ⌘J (ADR 0100): shows the agents that need you in turn, wrapping;
/// with none, a short toast and the pane unchanged.
#[gpui::test]
fn cmd_j_walks_the_agents_that_need_you(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let shown = |s: &mut Setup<'_>| s.app.read_with(s.cx, |a, _| a.layout().agent(a.focused()));
    agents(&mut s, &fake, vec![row(2, "/w", 2)]);
    s.cx.simulate_keystrokes("cmd-j");
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.notice().map(str::to_owned)),
        Some("No agent needs you".to_owned())
    );
    assert_ne!(shown(&mut s), Some(2));

    agents(
        &mut s,
        &fake,
        vec![row(2, "/w", 2), asking(3, 9), asking(4, 10)],
    );
    s.cx.simulate_keystrokes("cmd-j");
    assert_eq!(shown(&mut s), Some(3));
    s.cx.simulate_keystrokes("cmd-j");
    assert_eq!(shown(&mut s), Some(4));
    s.cx.simulate_keystrokes("cmd-j");
    assert_eq!(shown(&mut s), Some(3));
}

/// A question (ADR 0078): choices answer from the row and from the
/// pane header, Reply… opens the sheet for free text, and a question
/// that is closed (or an ended agent's) shows nothing.
#[gpui::test]
fn a_question_is_answered_from_the_row_the_header_and_the_sheet(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9), row(4, "/w", 4)]);
    assert!(s.cx.debug_bounds("row-question-3-Which branch?").is_some());
    assert!(s.cx.debug_bounds("row-reply-4").is_none());
    click(&mut s, "row-choice-3-dev");
    assert!(fake.calls().contains(&Call::Answer(3, 9, "dev".into())));
    // Not also the row's click: no pane took the agent.
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));
    // The agent asks again.
    agents(&mut s, &fake, vec![asking(3, 10), row(4, "/w", 4)]);

    // Reply…: the sheet with the text field.
    click(&mut s, "row-reply-3");
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned())
            .expect("answer sheet open");
    // Nothing typed: refused, still open.
    s.cx.simulate_keystrokes("cmd-enter");
    assert!(sheet.read_with(s.cx, |sh, _| sh.error.clone()).is_some());
    let field = sheet.read_with(s.cx, |sh, _| sh.reply.clone());
    field.update(s.cx, |f, cx| f.set_text("something else".into(), cx));
    s.cx.simulate_keystrokes("cmd-enter");
    assert!(
        fake.calls()
            .contains(&Call::Answer(3, 10, "something else".into()))
    );
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));
    agents(&mut s, &fake, vec![asking(3, 11), row(4, "/w", 4)]);

    // A choice in the sheet; Escape cancels.
    click(&mut s, "row-reply-3");
    s.cx.simulate_keystrokes("escape");
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));

    // The pane header strip.
    attach_model(&fake, PaneId(1), 3);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    click(&mut s, "pane-choice-3-main");
    assert!(fake.calls().contains(&Call::Answer(3, 11, "main".into())));
}

fn answers(fake: &Fake) -> Vec<Call> {
    fake.calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Answer(..)))
        .collect()
}

fn asking_with(id: u64, question_id: u64, text: &str, choices: &[&str]) -> AgentRow {
    let mut r = asking(id, question_id);
    let q = r.info.reported.as_mut().unwrap().question.as_mut().unwrap();
    q.text = text.into();
    q.choices = choices.iter().map(|c| (*c).to_owned()).collect();
    r
}

/// After a choice is clicked (ADR 0190) the row and the pane show what
/// was sent instead of the choices, and no second answer goes, from
/// either, until the question closes; a new question takes answers.
#[gpui::test]
fn a_sent_answer_shows_and_is_not_sent_twice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    attach_model(&fake, PaneId(1), 3);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    let main_in_row = center(&mut s, "row-choice-3-main");
    let main_in_pane = center(&mut s, "pane-choice-3-main");
    click(&mut s, "row-choice-3-dev");
    assert_eq!(answers(&fake), [Call::Answer(3, 9, "dev".into())]);
    for sent in ["row-sent-3", "pane-sent-3"] {
        assert!(drawn(&mut s, sent), "{sent}");
    }
    // Inside the row's block, at the sidebar's width.
    let block = s.cx.debug_bounds("row-block-3").unwrap();
    let text = s.cx.debug_bounds("row-sent-text-3").unwrap();
    assert!(text.right() <= block.right(), "{text:?} in {block:?}");
    // Where the other choice was, a click sends nothing.
    for at in [main_in_row, main_in_pane] {
        s.cx.simulate_click(at, Modifiers::none());
        s.cx.run_until_parked();
    }
    assert_eq!(answers(&fake).len(), 1);
    // Nor from the keys, or the pane's choice event.
    s.cx.simulate_keystrokes("ctrl-alt-1");
    s.ws.update(s.cx, |w, cx| w.answer_with(3, 9, "main".into(), cx));
    assert_eq!(answers(&fake).len(), 1);
    // fleetd closes it and the agent asks again: choices are back.
    agents(&mut s, &fake, vec![asking(3, 12)]);
    click(&mut s, "pane-choice-3-main");
    assert_eq!(
        answers(&fake).last(),
        Some(&Call::Answer(3, 12, "main".into()))
    );
}

/// ⌃⌥1…⌃⌥6 answer the focused pane's agent's question with that choice,
/// and ⌃⌥↩ opens the Answer sheet (ADR 0190); the focused pane shows
/// the keys.
#[gpui::test]
fn the_keys_choose_and_reply(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    attach_model(&fake, PaneId(1), 3);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    assert!(drawn(&mut s, "pane-keys-3"));
    // No choice 3: nothing sent.
    s.cx.simulate_keystrokes("ctrl-alt-3");
    assert!(answers(&fake).is_empty());
    s.cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_some()));
    s.cx.simulate_keystrokes("escape");
    s.cx.simulate_keystrokes("ctrl-alt-2");
    assert_eq!(answers(&fake), [Call::Answer(3, 9, "dev".into())]);
}

/// The sidebar's keyboard row (ADR 0172) takes the keys while the list
/// has the keyboard, and shows them.
#[gpui::test]
fn the_keys_answer_the_keyboard_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![row(2, "/w", 2), asking(3, 9)]);
    s.ws.update_in(s.cx, |w, window, _| window.focus(&w.sidebar_focus));
    s.cx.run_until_parked();
    // Down to the asking row.
    while !drawn(&mut s, "tab-3-focus") {
        s.cx.simulate_keystrokes("down");
    }
    assert!(drawn(&mut s, "row-keys-3"));
    // A pane showing another asking agent shows no keys meanwhile: they
    // are the row's.
    agents(
        &mut s,
        &fake,
        vec![row(2, "/w", 2), asking(3, 9), asking(4, 10)],
    );
    attach_model(&fake, PaneId(1), 4);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    assert!(drawn(&mut s, "pane-question-4-Which branch?"));
    assert!(!drawn(&mut s, "pane-keys-4"));
    s.cx.simulate_keystrokes("ctrl-alt-1");
    assert_eq!(answers(&fake), [Call::Answer(3, 9, "main".into())]);
    // Answered already: a notice, nothing sent.
    s.cx.simulate_keystrokes("ctrl-alt-2");
    assert_eq!(answers(&fake).len(), 1);
    assert_eq!(
        s.app.read_with(s.cx, |a, _| a.notice().map(str::to_owned)),
        Some("Already answered; waiting for the agent".to_owned())
    );
}

/// The layout rules on screen (ADR 0190): a long question is clamped
/// with More, long choices stack, and a `(Recommended)` one is
/// highlighted; a short question with short choices is none of these.
#[gpui::test]
fn long_questions_clamp_and_stack_and_recommended_stands_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let long_text = "Should I rebase the stack onto main now? ".repeat(13);
    let long_text = &long_text[..500];
    let long_choices: Vec<String> = (1..=6)
        .map(|i| format!("Option {i}: {}", "a fairly long label here ".repeat(3))[..60].to_owned())
        .collect();
    let mut long_choices: Vec<&str> = long_choices.iter().map(String::as_str).collect();
    let recommended = format!("{} (Recommended)", &long_choices[1][..40]);
    long_choices[1] = &recommended;
    agents(
        &mut s,
        &fake,
        vec![
            asking_with(3, 9, "Merge?", &["yes", "no"]),
            asking_with(4, 10, long_text, &long_choices),
            asking_with(5, 11, "Ship?", &["Go (Recommended)", "Wait"]),
        ],
    );
    // Short: not clamped, side by side, nothing highlighted.
    for none in [
        "row-recommended-3-0",
        "row-clamped-3",
        "row-more-3",
        "row-stacked-3",
        "pane-recommended-3-0",
    ] {
        assert!(!drawn(&mut s, none), "{none}");
    }
    let (yes, no) = (
        s.cx.debug_bounds("row-choice-3-yes").unwrap(),
        s.cx.debug_bounds("row-choice-3-no").unwrap(),
    );
    assert_eq!(yes.top(), no.top(), "side by side");
    assert!(drawn(&mut s, "row-recommended-5-0"));
    assert!(!drawn(&mut s, "row-recommended-5-1"));
    // A stacked label fills its button, short or long: it is not squeezed
    // to nothing or pushed past the edge.
    let long_marked: &'static str =
        Box::leak(format!("row-choice-4-{recommended}").into_boxed_str());
    for (label, button) in [
        ("row-recommended-5-0", "row-choice-5-Go (Recommended)"),
        ("row-recommended-4-1", long_marked),
    ] {
        let l = s.cx.debug_bounds(label).unwrap();
        let b = s.cx.debug_bounds(button).unwrap();
        assert!(l.size.width > b.size.width * 0.8, "{label}: {l:?} in {b:?}");
        assert!(l.right() <= b.right(), "{label} past the edge");
    }
    // Long: clamped with More, stacked, the marked one highlighted.
    assert!(drawn(&mut s, "row-recommended-4-1"));
    assert!(drawn(&mut s, "row-clamped-4"));
    assert!(drawn(&mut s, "row-stacked-4"));
    // No choice is wider than the block; each is on a line of its own.
    let block = s.cx.debug_bounds("row-stacked-4").unwrap();
    let mut tops = Vec::new();
    for c in &long_choices {
        let sel: &'static str = Box::leak(format!("row-choice-4-{c}").into_boxed_str());
        let b = s.cx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        assert!(
            b.right() <= block.right() + gpui::px(0.5),
            "{sel} overflows"
        );
        tops.push(b.top());
    }
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "one per line");
    // More shows the whole question; Less clamps it again.
    let question: &'static str = Box::leak(format!("row-question-4-{long_text}").into_boxed_str());
    let clamped = s.cx.debug_bounds(question).unwrap().size.height;
    let expanded = |s: &mut Setup<'_>| {
        s.ws.read_with(s.cx, |w, _| w.expanded_questions.contains(&(4, 10)))
    };
    click(&mut s, "row-more-4");
    assert!(expanded(&mut s));
    assert!(s.cx.debug_bounds(question).unwrap().size.height > clamped);
    click(&mut s, "row-more-4");
    assert!(!expanded(&mut s));
    assert_eq!(s.cx.debug_bounds(question).unwrap().size.height, clamped);
}

/// A question that was answered (the agent reported on) or whose agent
/// ended shows nothing.
#[gpui::test]
fn a_closed_question_shows_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9), asking(4, 10)]);
    assert!(s.cx.debug_bounds("row-reply-3").is_some());
    assert!(s.cx.debug_bounds("row-reply-4").is_some());
    let mut gone = asking(3, 9);
    gone.info.set_state(AgentState::Exited);
    agents(&mut s, &fake, vec![gone, row(4, "/w", 4)]);
    assert!(s.cx.debug_bounds("row-reply-3").is_none());
    assert!(s.cx.debug_bounds("row-reply-4").is_none());
}

/// Rename: a double-click on the name in the row or the header, or
/// Rename… in the row and pane menus.
#[gpui::test]
fn rename_from_row_header_and_menus(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![named(3, "old-name", &[])]);
    double_click(&mut s, "tab-3-name");
    let sheet = s.ws.read_with(s.cx, |w, _| w.rename_sheet().cloned());
    let text = sheet
        .expect("rename sheet open")
        .read_with(s.cx, |sh, cx| sh.name.read(cx).text().to_owned());
    assert_eq!(text, "old-name");
    rename_to(&mut s, "  new-name ");
    assert!(fake.calls().contains(&Call::Rename(3, "new-name".into())));
    assert!(s.ws.read_with(s.cx, |w, _| w.rename_sheet().is_none()));

    // A bad name keeps the sheet open; Escape cancels.
    pick_row(&mut s, 3, RowMenuItem::Rename);
    rename_to(&mut s, "123");
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.rename_sheet().cloned())
            .unwrap();
    assert!(sheet.read_with(s.cx, |sh, _| sh.error.clone()).is_some());
    s.cx.simulate_keystrokes("escape");
    assert!(s.ws.read_with(s.cx, |w, _| w.rename_sheet().is_none()));

    // The header: shown in pane 1.
    attach_model(&fake, PaneId(1), 3);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    double_click(&mut s, "pane-1-name");
    rename_to(&mut s, "from-header");
    assert!(
        fake.calls()
            .contains(&Call::Rename(3, "from-header".into()))
    );
    s.ws.update_in(s.cx, |ws, window, cx| {
        let epoch = ws.epoch;
        ws.pane_menu_pick(PaneId(1), PaneMenuItem::Rename, epoch, window, cx);
    });
    rename_to(&mut s, "from-menu");
    assert!(fake.calls().contains(&Call::Rename(3, "from-menu".into())));
}

fn label_rows(s: &mut Setup<'_>) -> Vec<String> {
    labels_sheet(s).read_with(s.cx, |sh, cx| {
        sh.rows
            .iter()
            .map(|r| r.read(cx).text().to_owned())
            .collect()
    })
}

fn set_label_row(s: &mut Setup<'_>, index: usize, text: &str) {
    let field = labels_sheet(s).read_with(s.cx, |sh, _| sh.rows[index].clone());
    let text = text.to_owned();
    field.update(s.cx, |f, cx| f.set_text(text, cx));
}

/// Edit Labels… in the row and pane menus: the editable labels as
/// rows (not the name or `fleet.*`); add, edit and remove go out as
/// one `SetLabels`.
#[gpui::test]
fn edit_labels_from_row_and_pane_menus(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let labels = [("role", "coder"), ("team", "core"), ("fleet.parent", "2")];
    agents(&mut s, &fake, vec![named(3, "otter", &labels)]);
    pick_row(&mut s, 3, RowMenuItem::EditLabels);
    assert_eq!(label_rows(&mut s), ["role=coder", "team=core"]);
    assert!(s.cx.debug_bounds("labels-sheet").is_some());

    // Edit one, remove one, add one; Return saves.
    set_label_row(&mut s, 0, "role = reviewer");
    click(&mut s, "label-remove-1");
    assert_eq!(label_rows(&mut s), ["role = reviewer"]);
    labels_sheet(&mut s).update_in(s.cx, |sh, window, cx| sh.add_row(window, cx));
    set_label_row(&mut s, 1, "new=1");
    s.cx.simulate_keystrokes("enter");
    assert_eq!(
        fake.calls().last(),
        Some(&Call::SetLabels(
            3,
            vec![
                ("new".into(), "1".into()),
                ("role".into(), "reviewer".into())
            ],
            vec!["team".into()]
        ))
    );
    assert!(s.ws.read_with(s.cx, |w, _| w.labels_sheet().is_none()));

    // A bad row keeps the sheet open; Escape cancels; no change sends
    // nothing.
    let before = fake.calls().len();
    pick_row(&mut s, 3, RowMenuItem::EditLabels);
    set_label_row(&mut s, 0, "name=x");
    s.cx.simulate_keystrokes("enter");
    let sheet = labels_sheet(&mut s);
    assert!(sheet.read_with(s.cx, |sh, _| sh.error.clone()).is_some());
    s.cx.simulate_keystrokes("escape");
    assert!(s.ws.read_with(s.cx, |w, _| w.labels_sheet().is_none()));
    pick_row(&mut s, 3, RowMenuItem::EditLabels);
    s.cx.simulate_keystrokes("enter");
    assert!(s.ws.read_with(s.cx, |w, _| w.labels_sheet().is_none()));
    assert_eq!(fake.calls().len(), before);

    // The pane menu: shown in pane 1.
    attach_model(&fake, PaneId(1), 3);
    s.ui.try_send(UiEvent::PaneChanged(PaneId(1))).unwrap();
    s.cx.run_until_parked();
    s.ws.update_in(s.cx, |ws, window, cx| {
        let epoch = ws.epoch;
        ws.pane_menu_pick(PaneId(1), PaneMenuItem::EditLabels, epoch, window, cx);
    });
    s.cx.run_until_parked();
    assert_eq!(label_rows(&mut s), ["role=coder", "team=core"]);
}

fn chip_query(s: &mut Setup<'_>) -> String {
    s.ws.read_with(s.cx, |w, cx| w.filter_field.read(cx).text().to_owned())
}

/// A plain click on a label chip is the row's click: it shows the agent
/// and leaves the filter alone (ADR 0162).
#[gpui::test]
fn a_click_on_a_label_chip_shows_the_agent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            named(1, "otter", &[("role", "reviewer")]),
            named(2, "falcon", &[("role", "coder")]),
        ],
    );
    click(&mut s, "tab-1-chip-role");
    assert_eq!(chip_query(&mut s), "");
    let pane = focused(&mut s);
    assert_eq!(shown(&mut s, pane), Some(1));
}

/// ⌥-click on a label chip filters the sidebar by it; a second ⌥-click
/// clears it. The click is not the row's.
#[gpui::test]
fn an_option_click_on_a_label_chip_filters_the_sidebar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(
        &mut s,
        &fake,
        vec![
            named(1, "otter", &[("role", "reviewer")]),
            named(2, "falcon", &[("role", "coder")]),
        ],
    );
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    let at = center(&mut s, "tab-1-chip-role");
    s.cx.simulate_click(at, alt);
    s.cx.run_until_parked();
    assert_eq!(chip_query(&mut s), "role=reviewer");
    assert_eq!(tabs_drawn(&mut s), [1], "filtered out");
    let pane = focused(&mut s);
    assert_eq!(shown(&mut s, pane), None);
    let at = center(&mut s, "tab-1-chip-role");
    s.cx.simulate_click(at, alt);
    s.cx.run_until_parked();
    assert_eq!(chip_query(&mut s), "");
    let mut all = tabs_drawn(&mut s);
    all.sort();
    assert_eq!(all, [1, 2]);
}

/// The Answer field is a text box (#233): Return adds a line, ⌘Return
/// sends.
#[gpui::test]
fn the_answer_box_keeps_lines_and_cmd_return_sends(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    click(&mut s, "row-reply-3");
    s.cx.simulate_input("rebase");
    s.cx.simulate_keystrokes("enter");
    s.cx.simulate_input("then test");
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_some()));
    s.cx.simulate_keystrokes("cmd-enter");
    assert!(
        fake.calls()
            .contains(&Call::Answer(3, 9, "rebase\nthen test".into()))
    );
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));
}

/// The chip's menu: Filter by toggles the filter as ⌥-click does; Copy
/// puts `key=value` on the clipboard.
#[gpui::test]
fn a_chips_menu_filters_and_copies(cx: &mut TestAppContext) {
    use crate::core::labels::{ChipMenuItem, ChipTarget};
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![named(1, "otter", &[("team", "core")])]);
    let target = ChipTarget::Label {
        key: "team".into(),
        value: "core".into(),
    };
    let pick = |s: &mut Setup<'_>, item: ChipMenuItem| {
        let target = target.clone();
        s.ws.update(s.cx, |w, cx| w.chip_menu_pick(&target, item, cx));
        s.cx.run_until_parked();
    };
    pick(&mut s, ChipMenuItem::Filter);
    assert_eq!(chip_query(&mut s), "team=core");
    pick(&mut s, ChipMenuItem::Filter);
    assert_eq!(chip_query(&mut s), "");
    pick(&mut s, ChipMenuItem::Copy);
    let copied = s.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("team=core"));
}

/// Many labels stay on one line of chips, ending in "+N".
#[gpui::test]
fn many_label_chips_stay_on_one_line(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    let pairs: Vec<(String, String)> = (0..10)
        .map(|i| (format!("key{i}"), format!("value{i}")))
        .collect();
    let labels: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    agents(&mut s, &fake, vec![named(1, "otter", &labels)]);
    s.cx.run_until_parked();
    let drawn: Vec<_> = pairs
        .iter()
        .filter_map(|(k, _)| {
            s.cx.debug_bounds(Box::leak(format!("tab-1-chip-{k}").into_boxed_str()))
        })
        .collect();
    assert!(!drawn.is_empty() && drawn.len() < 10, "{}", drawn.len());
    // One line: every chip at the same top.
    assert!(drawn.iter().all(|b| b.origin.y == drawn[0].origin.y));
    let more = s.cx.debug_bounds("tab-1-chip-more").expect("a +N chip");
    assert_eq!(more.origin.y, drawn[0].origin.y);
    let exact: &'static str = Box::leak(format!("tab-1-chip-more-{}", 10 - drawn.len()).into());
    assert!(s.cx.debug_bounds(exact).is_some(), "{exact}");
}

/// A refused rename (#235) keeps the sheet open with fleetd's error and
/// the typed name; Rename is off while it waits.
#[gpui::test]
fn a_refused_rename_keeps_its_sheet(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![named(3, "old-name", &[])]);
    fake.refuse_next_edit("name \"taken\" is in use");
    pick_row(&mut s, 3, RowMenuItem::Rename);
    rename_to(&mut s, "taken");
    assert!(fake.calls().contains(&Call::Rename(3, "taken".into())));
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.rename_sheet().cloned())
            .expect("still open");
    sheet.read_with(s.cx, |sh, cx| {
        assert_eq!(sh.error.as_deref(), Some("name \"taken\" is in use"));
        assert_eq!(sh.name.read(cx).text(), "taken");
        assert!(!sh.saving);
    });
    // Fixed, it goes and closes.
    rename_to(&mut s, "fresh");
    assert!(fake.calls().contains(&Call::Rename(3, "fresh".into())));
    assert!(s.ws.read_with(s.cx, |w, _| w.rename_sheet().is_none()));
}

/// A refused label edit (#235) keeps the sheet open with the error and
/// the rows as typed.
#[gpui::test]
fn a_refused_label_edit_keeps_its_sheet(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![named(3, "otter", &[("role", "coder")])]);
    fake.refuse_next_edit("no agent 3");
    pick_row(&mut s, 3, RowMenuItem::EditLabels);
    set_label_row(&mut s, 0, "role=reviewer");
    s.cx.simulate_keystrokes("enter");
    assert!(matches!(fake.calls().last(), Some(Call::SetLabels(3, ..))));
    let sheet = labels_sheet(&mut s);
    sheet.read_with(s.cx, |sh, _| {
        assert_eq!(sh.error.as_deref(), Some("no agent 3"));
        assert!(!sh.saving);
    });
    assert_eq!(label_rows(&mut s), ["role=reviewer"]);
}

/// A refused answer (#235) keeps the sheet open with the error and the
/// typed answer.
#[gpui::test]
fn a_refused_answer_keeps_its_sheet(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    fake.refuse_next_edit("agent 3 is not running");
    click(&mut s, "row-reply-3");
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned())
            .expect("answer sheet open");
    let field = sheet.read_with(s.cx, |sh, _| sh.reply.clone());
    field.update(s.cx, |f, cx| f.set_text("rebase first".into(), cx));
    sheet.update(s.cx, |sh, cx| sh.submit(cx));
    s.cx.run_until_parked();
    assert!(
        fake.calls()
            .contains(&Call::Answer(3, 9, "rebase first".into()))
    );
    let open = s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned());
    assert_eq!(open.as_ref(), Some(&sheet));
    sheet.read_with(s.cx, |sh, cx| {
        assert_eq!(sh.error.as_deref(), Some("agent 3 is not running"));
        assert_eq!(sh.reply.read(cx).text(), "rebase first");
    });
    // Refused, so not on its way (ADR 0190): sending again goes.
    sheet.update(s.cx, |sh, cx| sh.submit(cx));
    s.cx.run_until_parked();
    assert_eq!(answers(&fake).len(), 2);
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));
}

/// The Answer sheet after a choice went (ADR 0190): it says an answer is
/// already on its way, and sends nothing.
#[gpui::test]
fn the_sheet_does_not_send_a_second_answer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    s.ws.update_in(s.cx, |w, window, cx| w.open_answer(3, window, cx));
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned())
            .expect("answer sheet open");
    s.ws.update(s.cx, |w, cx| w.answer_with(3, 9, "dev".into(), cx));
    let field = sheet.read_with(s.cx, |sh, _| sh.reply.clone());
    field.update(s.cx, |f, cx| f.set_text("main after all".into(), cx));
    sheet.update(s.cx, |sh, cx| sh.submit(cx));
    s.cx.run_until_parked();
    assert_eq!(answers(&fake), [Call::Answer(3, 9, "dev".into())]);
    sheet.read_with(s.cx, |sh, _| {
        assert_eq!(
            sh.error.as_deref(),
            Some(crate::app::answer_sheet::ALREADY_SENT)
        );
    });
}

/// The question closing under an open Answer sheet (#235) keeps it open
/// with the typed answer: it says the answer was not sent, Send is off,
/// and Copy puts the answer on the clipboard.
#[gpui::test]
fn the_answer_sheet_survives_its_question_closing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut s = setup(cx, &fake, dir.path());
    agents(&mut s, &fake, vec![asking(3, 9)]);
    click(&mut s, "row-reply-3");
    let sheet =
        s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned())
            .expect("answer sheet open");
    let field = sheet.read_with(s.cx, |sh, _| sh.reply.clone());
    field.update(s.cx, |f, cx| f.set_text("half written".into(), cx));
    // Answered elsewhere: the question goes.
    agents(&mut s, &fake, vec![row(3, "/w", 3)]);
    let open = s.ws.read_with(s.cx, |w, _| w.answer_sheet().cloned());
    assert_eq!(open.as_ref(), Some(&sheet));
    sheet.read_with(s.cx, |sh, cx| {
        assert!(sh.closed);
        assert_eq!(
            sh.error.as_deref(),
            Some(crate::app::answer_sheet::QUESTION_CLOSED)
        );
        assert_eq!(sh.reply.read(cx).text(), "half written");
    });
    // Send does nothing now.
    sheet.update(s.cx, |sh, cx| sh.submit(cx));
    s.cx.run_until_parked();
    assert!(!fake.calls().iter().any(|c| matches!(c, Call::Answer(..))));
    sheet.update(s.cx, |sh, cx| sh.copy(cx));
    let copied = s.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("half written"));
    s.cx.simulate_keystrokes("escape");
    assert!(s.ws.read_with(s.cx, |w, _| w.answer_sheet().is_none()));
}
