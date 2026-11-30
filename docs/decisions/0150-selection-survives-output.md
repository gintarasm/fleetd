# 0150 — A selection survives agent output

**Status:** accepted · 2026-11-30 (issue #217, umbrella #216)

**Supersedes:** the note in [0082](0082-gui-terminal-keys.md) that output drops a selection touching the grid.

## Context

`PaneModel::on_output` dropped any selection touching the grid on every output chunk. Agents repaint spinners about every 100 ms, so a drag-select vanished mid-drag, ⌘A then ⌘C copied nothing and a double-clicked path could not be copied while an agent worked.

## Decision

- **Output keeps a selection.** Before feeding a chunk the pane takes the text of the selection's grid part (from grid row 0 on); after it, that text is taken again from the same cells. The selection is dropped only when the text differs (the agent overwrote or erased selected cells), so output on other rows, a spinner, a title, a bell or a cursor move keep it.
- **Lines that scroll into history are followed.** When a chunk scrolls `n` lines off the grid, every end of the selection on `Grid(r)` moves to `History(end + r)` for `r < n` (`end` being the history's end line before the chunk) and to `Grid(r - n)` otherwise, so it stays on the same text. An erase of the screen that pushes it into history therefore keeps the selection on its text there.
- **Dropped regardless of text:** erasing the saved lines (`CSI 3 J`), switching between the primary and alternate screen (for a selection on the grid), a resize (for a selection on the grid), a re-attach, and history lines dropped by the cap (as before).
- Plain strings are compared rather than hashes: the text is built anyway, only while a selection touches the grid, and only for its grid part, so the cost is bounded by the grid size per chunk.

## Consequences

- A scroll region (`DECSTBM`) that moves rows inside the grid without scrolling into history is seen as changed text and drops the selection; following it would need the terminal to report region scrolls.
- No cost on the output path without a selection on the grid.
