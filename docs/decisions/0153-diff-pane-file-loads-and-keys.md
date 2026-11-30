# 0153 — Diff pane: one-file loads by key, and its keys

**Status:** accepted · 2026-11-30 (issues #231, #238; umbrella #216)

**Amends:** [0094](0094-gui-diff-view-and-actions.md) (the diff pane), on how an omitted file's hunks are asked for and which keys the pane takes.

## Decision

- **A one-file reply is matched by key, not index.** Expanding an omitted file asks for it with its own request id (a counter apart from the whole-diff one, so opening a file never makes a refresh's reply stale). `core::diff::FileLoads` keeps, per file key, the newest request's id and the `against` it was asked under. A reply is used only if it is that newest request and the pane still shows that `against`; otherwise it is dropped. `DiffDoc::fill_file(key, …)` finds the file by key; a key no longer in the diff changes nothing. Switching `against` forgets every pending one.
- **Loads are visible.** While its hunks are on their way an opened omitted file is expanded with a `Loading…` note row; a failed load replaces it with `Cannot load this file: <why>` (no more `eprintln!`). Collapsing and expanding a failed file asks again. A Run Action… view has no one-file call, so its omitted files say so in the note.
- **A refresh keeps what the user opened.** `DiffDoc::carry_over(old)` keeps files the user collapsed collapsed (as before) and re-opens omitted files the user opened and left open: they show `Loading…` and are asked for again, unless a request for them under the same `against` is still on its way (its reply fills them).
- **Keys** (the pane focused): `n` / `p` and ⌥↓ / ⌥↑ scroll the next / previous shown hunk header to the top (`DiffDoc::next_hunk` / `prev_hunk`; collapsed files have no shown hunks and are skipped); Page Up / Page Down move a viewport; Home / End go to the first / last row; ⌥Space or ⌥-click on a file header collapses every file, or expands them all when all are collapsed (an omitted file not yet asked for stays collapsed, so this never fetches files); ⌘C with no selection copies the hunk under the top row (`DiffDoc::hunk_text`).
- **The top row** the keys move from is the row they last scrolled to, until the rows change or the wheel scrolls; otherwise it is read from the scroll offset. The sticky header always reads the offset.

## Consequences

- Rows are still laid out once per reply; the new navigation walks the shown-row list on a key press only. Nothing new runs per frame.
