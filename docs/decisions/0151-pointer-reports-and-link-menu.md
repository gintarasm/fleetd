# 0151 — Any-motion mouse reports, IME at a hidden cursor, the link context menu

**Status:** accepted · 2026-11-30 (issues #218, #219, #223; umbrella #216)

Builds on [0018](0018-m1-protocol-and-node.md) (modes carried in snapshots) and [0095](0095-gui-terminal-focus-shift-click-drag-scroll.md).

## Context

- fleet-term parsed DECSET 1003 (any-motion tracking) but the GUI only reported presses, releases and drags, so TUIs that hover (menus, helix/htop, tooltips) heard nothing.
- The IME's marked text and candidate window went to the top-left cell whenever the program hid its cursor. Ink-based agents (Claude Code) hide it (`?25l`) while it still sits on their input line.
- A right-click on the grid offered no way to act on a link; links opened only with ⌘-click. ⌘-hover also underlined links under a sheet covering the pane and checked the disk on every pointer move.

## Decision

- **Motion reports.** `MouseKind::Motion` encodes as button 3 + 32 (SGR `CSI < 35;x;y M`; X10 and UTF-8 as other reports, with modifiers). It is reported only with 1003 on (not 1000 or 1002), with no button held, while the pointer is over the grid's hitbox (nothing in front of it, not the header or the padding), the view is live (not scrolled up) and Shift is not held, as for other reports. One report per new cell: moves within the cell send nothing; leaving the grid forgets the cell, so coming back reports it again. Held-button moves stay `Drag` reports.
- **IME position.** The marked text goes to the cursor cell whether the cursor shows or not, clamped onto the grid; only a scrolled-up view puts it at the top left.
- **Link menu.** A right-click on the grid (when the program does not take the mouse) carries the link under the pointer in `PaneEvent::ContextMenu`. The menu then starts with Open Link and Copy Link for a URL (OSC 8 or detected), or Open File, Copy Path and Reveal in Finder for a file, then a separator. Open reuses ⌘-click's opener (browser, or the editor at line and column); Copy Path copies the absolute path without line or column; Reveal runs `open -R` (falling back to opening the folder). The view acts on the picked item; the workspace passes the link through.
- **Hover.** The pane remembers whether the pointer was over its grid's uncovered hitbox at the last move; ⌘-hover (and ⌘ pressed without a move) underlines only then. While ⌘ is held, whether a path is a file is checked once per path and remembered until ⌘ is released.

## Consequences

- A 1003 program gets at most one report per cell crossed, never while the user reads history.
- `PaneEvent` is no longer `Copy` (it carries the link).
- A file created or removed while ⌘ stays held is seen after ⌘ is released and pressed again.
