# 0172 — GUI: arrow keys in the sidebar list

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #228). Extends the sidebar focus of [0060](0060-gui-sidebar-filter.md), the selection of [0083](0083-gui-send-to-agents.md) and the tree of [0074](0074-sidebar-tree-and-fleet-tree.md); ⏎ uses the reveal path of [0165](0165-gui-picking-an-agent-reveals-it.md).

## Context

The list took only Escape, Space (peek) and typing. There was no way to move through it from the keyboard, and Space needed a mouse click first to pick a row.

## Decision

- **The keyboard row** is the selection's anchor, so Space peeks at it. It has a focus ring (an accent border, which moves nothing) while the list has the keyboard.
- **↑/↓** move it through the rows as drawn, so rows in collapsed groups and under closed parents are skipped. It stops at the ends and drops the ⌘/⇧ picks. Without a keyboard row, the move starts from the focused pane's agent, else from the first row (↓) or the last (↑).
- **⇧↑/⇧↓** extend the selection from where the extending started, and shrink it on the way back. Rows picked outside that run stay.
- **⏎** reveals the row's agent (0165).
- **←** closes the row's open children. On any other child it goes to the parent, as outline views do. On a root it collapses the group. **→** opens closed children.
- **A collapsed group** that holds the keyboard row shows the ring on its header. → opens it again, ↑/↓ go to the rows around it, and ⏎ does nothing. Headers are not otherwise stops.
- **While filtering,** the arrows do not change anything the filter holds open: no parents are closed, and while text is typed no groups either. So nothing is remembered that was never seen.
- **↓ in the filter field** moves to the first row listed. It is taken in the capture phase, because the field would otherwise move its caret.
- **Scrolling:** a keyboard move scrolls the list just far enough to show the ring. Nothing else scrolls it.
- The pure parts are `core::keyboard_nav` (`next_row`, `tree_arrow`) and `RowSelection::move_to` and `extend_to`.
