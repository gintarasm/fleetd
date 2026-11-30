# 0165 — GUI: picking an agent reveals the pane already showing it

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #225). Amends [0061](0061-gui-workspace-tabs.md) ("clicking it shows it in the focused pane"); extends the graph's reveal of [0073](0073-graph-view.md) and the project reveal of [0143](0143-gui-projects.md) to every pick.

## Context

The palette's agent rows, the ⌃Tab switcher, a Search All Agents hit, a sidebar row click (and since [0162](0162-gui-chip-click-shows-the-agent.md) a chip click), notifications and ⌘J all showed the agent in the focused pane. An agent already in another pane or another tab was attached a second time. The palette and the switcher list every project's agents (0143), so a pick from project B while A was shown put B's agent into A's saved tabs, where A's sidebar never lists it. Only the graph focused a pane already showing the agent.

## Decision

- **One path for every pick of an agent:** `AppState::reveal_in_project`. It shows the agent's project first when another is shown (0143), then `reveal_agent`: the pane already showing the agent (the shown tab's focused pane first, then the shown tab's others, then other tabs', `core::graph::pane_showing`) is selected and focused; only when none shows it does the focused pane show it. It returns the pane.
- Used by the palette's agent rows, the ⌃Tab switcher, Search All Agents (whose find runs in the returned pane), a sidebar row or chip click, the sidebar filter's ⏎, Peek's Open in Pane, notifications, toasts, the status menu and ⌘J.
- **Not** by what names a pane on purpose: an empty pane's chooser, a drop on a pane, ⌘⇧T, a split, a new agent's own spawn, and the `input` bench.
- **Rows name the project.** The palette's and the switcher's agent rows start their detail with the agent's project (by label or by folder, `Membership::project_of`) and match `project=<name>` even when membership is by folder.
- **⌘⌥P over the palette** closes it and opens the project picker; over the project picker it closes it.

## Consequences

- The pane count never grows from a pick of an agent already on screen; to see an agent twice, drag it onto a pane or split.
- A pick can change the shown tab or project; the sidebar's "shown" marks follow, as for the graph.
