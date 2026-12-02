# 0190 — GUI: the agent question as a first-class element

**Status:** accepted · 2026-12-03 (issue #316)

**Builds on:** [0078](0078-questions.md) (questions, the Answer sheet), [0172](0172-gui-sidebar-arrow-keys.md) (the keyboard row), [0174](0174-window-glass-clear-pane-cards.md)/[0176](0176-window-glass-no-card-shadow.md) (window glass). Keeps #227's rule: nothing allocated per frame on the sidebar path.

## Context

The owner reported on 2026-12-03 that questions (up to 500 characters and 6 choices of up to 60) are hard to read in the pane header and unpleasant in the sidebar row. Three defects:

- The text had no clamp, so a long question made the row very tall and pushed the terminal down.
- Choices were `flex_none` buttons, so a 60-character label overflowed the sidebar.
- After a click nothing changed until fleetd's event arrived, and agents received the same answer twice.

## Decision

**One block on both surfaces** (`app::question_view`). It has a warning-coloured accent bar and border on `warning_tint`, matching the row's attention tint. A caption says "Needs your answer". Below it come the question text, then the choices, then Reply…. The pane strip sits inside the card's margins. It has no fill or shadow of its own beyond the tint, so under window glass it reads like the sidebar's attention rows.

**Readable text.** Row: 12 pt (callout). Pane: 13 pt with 19 pt lines, and lines no longer than 640 pt however wide the pane. Text is in `theme.text`, not the warning colour.

**Clamp with More.** A question that would take more than 3 lines is clamped with an ellipsis, and **More/Less** shows the whole text in place. "More than 3 lines" is estimated at about 30 characters a line in the row and 90 in the pane (`core::question::is_long`, which counts characters, not glyph widths). Expansion is kept per question: the row's in the workspace as `(agent, question)` pairs, the pane's in its view. A new question starts clamped. The Answer sheet always shows the full text.

**Choice layout** (`core::question::choice_layout`). If every label fits a surface's inline limit (14 characters in the row, 32 in the pane), the buttons sit side by side and wrap. Otherwise they **stack**:

- in the row, one full-width button per line;
- in the pane, buttons with a 280 pt basis, so a wide pane takes two columns.

A stacked label wraps to at most 2 lines. A long label never overflows or squashes the others. Characters are counted, not bytes. Any `(Recommended)` label is longer than the row's limit, so a question with a recommended choice stacks in the row.

**Recommended.** A choice whose label contains `(Recommended)` (any case) has an accent border, accent tint and medium weight. Its text is unchanged: what is shown is what is sent.

**Reply…** is a text button in the accent colour, with no border or fill. It is clearly the free-text option and does not compete with the choices.

**Answered state** (`core::question::Answered`, kept in `AppState`). A choice click, a key, or a send from the Answer sheet records the answer for `(agent, question id)`:

- Until fleetd closes the question, the pane shows "✓ Sent ‹answer› · waiting for the agent" in place of the buttons, the narrower row shows "✓ Sent ‹answer›", and the graph card shows "✓ Sent" for Reply….
- A second answer to the same question is not sent, from any surface (from the sheet it shows "already on its way").
- The record is dropped when the question closes (the list changes) or the sheet's send is refused. A refusal drops only the send it belongs to (matched by its time), so a slow refusal cannot clear a later answer's record.
- A key that hits an answered question shows a notice, "Already answered; waiting for the agent".
- After 15 s with the question still open, the buttons come back so a lost answer can be sent again. A timer redraws at that point.

**Keys.**

- **⌃⌥1…⌃⌥6** answer with that choice; **⌃⌥↩** opens Reply….
- Target: while the sidebar list has the keyboard (0172), the keyboard row, but only when it is drawn with its ring (a row hidden in a collapsed group takes no answer). Otherwise, the focused pane's agent.
- They are window-wide bindings, so they work while a terminal has focus: gpui matches bindings before key-down listeners. ⌃⌥digits are not used by common terminal programs.
- The surface the keys act on shows the hints: the ring row, or the focused pane while it has the keyboard (not while the sidebar does). Hints are digit keycaps on the choices, plus a caption: "⌃⌥1… choose · ⌃⌥↩ reply" in the pane, and "⌃⌥↩ reply" in the narrow row.
- They are also in the Agent menu (Reply to Question…), the palette (Answer Question with Choice N, Reply to Question…), Settings › Keys, and the cheat sheet.

**Graph card.** Its size stays fixed, so it still shows one line of question text, now in `theme.text` after a warning accent tick. The whole text is its tooltip.

**No per-frame allocation (#227).** `AppState` keeps each open question as an `Arc<ShownQuestion>`: shared strings, plus the clamp and layout worked out once. It is rebuilt only on a non-quiet agent-list change, and a question that did not change keeps its `Arc`. The row and the pane draw from it with reference-count clones only. Element ids are static tuples (`("choice", i)` under `(row|pane, agent)`), not formatted strings. Debug selectors are test-only.

## Consequences

- `PaneChrome.question` is an `Arc<ShownQuestion>`, and the chrome carries `answer_sent`. `PaneEvent::Choose` carries the question id it drew, so a click on a replaced question is not answered with the new one's choice.
- `AppState::answer` takes `&mut self` and returns whether it sent.
- Layout limits are character estimates. A question just over or under a limit at a non-default sidebar width may show More when it fits, or clamp one line early. The Answer sheet always has the full text.
- Screenshots need the owner: screen capture is not available to agents (as in 0174/0176).
- Performance: not measured (`PERF_CI` is off, [0041](0041-perf-ci-switch.md)). The sidebar path allocates less than before: it no longer clones the question text, the choices or the element ids each frame.
