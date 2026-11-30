# 0156 — The menu bar reaches every shortcut

**Status:** accepted · 2026-11-30 (issues #226 and #230, part of #216)

Builds on [0080](0080-palette-lists-every-action.md) (every action in the palette) and [0103](0103-gui-peek.md) (peek).

## Context

The View menu held zoom only and the Window menu tab items only. The graph, projects, splits, closing and reopening panes, restart and kill, Show Changes, Save Output, the sidebar filter and ⌃Tab had shortcuts but no menu item, so they could not be found from the menu bar. The palette in turn lacked Peek, Group By, the status filters and Collapse/Expand All, which were mouse-only.

## Decision

- **Menus** (`app::menu_bar::menus`): fleet (Settings, Command Palette, Switch fleetd, Install agent skill, Quit), File (new agent, terminal and tab; splits; close pane and tab, reopen; save and open output), Edit (as before), Agent (restart, kill, rename, labels, duplicate, Save as Role, Peek, Show Changes, Send to Agents, Next Needs You, Remove Exited), View (graph, Switch Project, sidebar filter, status filters, Group By, Collapse/Expand All, Maximize, zoom), Window (tab moves, Next/Previous Agent, focus moves), Help. Send to Agents, Next Needs You and Remove Exited move from the app menu to Agent. An item whose action no focused view handles is greyed by gpui, as before.
- **Guard** (as 0080's): a test binds the keymap and fails when an action bound without a key context, with its exact value, is in no menu item and not in `NOT_IN_MENUS` with a reason. Left out: the numbered keys ⌘1…⌘4 (Focus Pane N) and ⌥⌘1…⌥⌘9 (Go to Tab N), which the palette lists. Bindings with a context (the terminal's, a text field's, the graph's, the diff pane's) are not checked. A second test keeps every action in one item only.
- **New unbound actions**, each a palette command and a menu item: `PeekFocused` (the sidebar's selected row, else the focused pane's agent; shown when there is one), `GroupByFolder`/`GroupByRepo` and `ShowAll`/`ShowNeedsYou`/`ShowRunning`/`ShowExited` (the palette hides the current choice), `CollapseAllGroups`/`ExpandAllGroups` (shown when some group, as grouped now, is expanded or collapsed). `PaletteState` gains `can_peek`, `group_by`, `status_filter`, `expanded_groups` and `collapsed_groups`.

## Consequences

- A new context-free key binding fails `cargo test -p fleet-gui` until it has a menu item or a reason.
- Collapse/Expand All change only the groups shown now; a collapsed group of another grouping or project stays as it was.
