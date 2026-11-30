# 0155 — Soft-wrapped lines copy as one line

**Status:** accepted · 2026-11-30 (issue #222, umbrella #216)

**Builds on:** [0018](0018-m1-protocol-and-node.md) (snapshot and history), [0150](0150-selection-survives-output.md) (a selection survives output). Related: [0046](0046-gui-clickable-links.md) and [0053](0053-gui-find-in-scrollback.md), which note the same limit for links and find.

## Context

A history line or grid row is one row of the agent's terminal, so a line longer than the terminal is wide (a command, a URL, a JSON blob) spans several rows. The pane's `selection_text` joined every row with `\n`, so such a line copied with hard newlines and ran broken when pasted into a shell; a triple-click selected only the row under the pointer. Alacritty knows which rows wrapped: it sets `Flags::WRAPLINE` on the last cell of a row it autowrapped from. That marker was dropped when rows became history lines, and the snapshot does not carry it (0018).

## Decision

- **fleet-term exposes the wrap.** `HistoryEvent::Line` becomes `Line { bytes, wrapped }`: `wrapped` is the row's `WRAPLINE`, read when the recorder renders the row (also for rows a shrinking resize pushes off). On autowrap the recorder scrolls the row off before alacritty marks it, so the row the cursor wraps from is marked by the recorder itself (it matters on a one-row region). `Terminal::row_wrapped(row)` answers the same for a visible row. The fuzz test against alacritty's own scrollback compares the flags too.
- **The node ignores it.** Stored history, history pages and the attach tail stay plain lines; their wrap is not known to the GUI.
- **The GUI keeps the marks of lines it saw scroll off live.** `PaneModel` keeps a map from history line number to the width the line wrapped at, filled from the history events of its own client grid, pruned with the lines the cap drops, and cleared on `CSI 3 J` and on (re)attach.
- **Copy joins a wrapped row to the next without `\n`.** A wrapped row's text is not trimmed; on a history line, where trailing default blanks are not stored, it is padded with spaces to the width it wrapped at, so a space that fell on the wrap is kept. Rows that ended with a real newline are joined with `\n` and trimmed as before.
- **Triple-click selects the logical line:** from the first row of the run of wrapped rows to the row that ends it, and dragging after it extends by logical lines.

## Consequences

- Lines from the attach tail, from history pages and from the snapshot's grid copy row by row as before (no marker); only output that arrived while the pane was attached copies as one line. Carrying the marker through the node's history and the snapshot can follow.
- Links and find still see one row at a time (the notes in 0046 and 0053 stand); they can use the same marks later.
- A wide character that did not fit in the last column leaves a blank there; a wrapped row copies it as a space.
- A selection's text (compared by 0150 to decide whether output changed it) is built the same way on the grid and in history, so a wrapped line scrolling off keeps its selection.
