# 0192 — GUI: sidebar tree guides, folded helpers and bubbled status

**Status:** accepted · 2026-12-03 (issue #318). Extends the sidebar tree of [0074](0074-sidebar-tree-and-fleet-tree.md) and the arrow keys of [0172](0172-gui-sidebar-arrow-keys.md); the statuses are [0042](0042-gui-agent-status.md)'s. Finished agents fold in [0194](0194-gui-finished-agents.md) (#317).

## Context

A child row differed from its parent only by a 12-point indent. With macro agents (a supervisor, its task agents, their code-reviewer and pr-watcher helpers, ADR 0175 and the macro-agents roles), the hierarchy did not read at a glance, and helpers took as much room as the task agents they serve.

The issue listed five ideas: tree guides, a grouping container, role cues, collapse with bubbled status, and depth readability. This ADR records which were taken.

## Decision

- **Tree guides, not tint.** Each nested row draws thin (1 pt, the tertiary text colour at 45 %) lines in the indent its ancestors leave, like a file tree: an elbow from its parent's line (├ when more siblings follow, └ for the last), and a straight line for each ancestor level whose branch goes on below. The lines span the 2-point gap between rows, so they join. The indent stays 12 points; guides carry the structure, so deep trees do not eat the chip line (`chip_budget`). No grouping card or tinted background: a tint per depth stacks badly on Window glass (0174/0176) and fights the focused, picked, rang and new-child tints a row already has.
- **Pure data, no allocation.** `RowLayout` (still `Copy`) gains `last` (the elbow's shape) and `guides`, a `u64` bit set (bit *l*: the line under the depth-*l* ancestor passes this row). `arrange` fills them on the walk it already does. The view draws plain absolutely-placed divs from the bits through an iterator, so the frame allocates no list per row (#227). Levels past 64 draw no passing line.
- **Helpers by depth.** A row at depth ≥ 2 (`HELPER_DEPTH`) is a helper: in the macro-agent tree that is a task agent's code-reviewer or pr-watcher. Depth is known without a role list (the GUI lists roles only when a view asks, never at launch) and works for agents without a role. A helper's row is one compact line: no git/preview line and no chip line, the name a size smaller in the secondary colour, and its role chip (if any) inline after the name; short of room, the chip is cut before the name. Its question block (0078) still shows.
- **Role cues.** The role chip (0135) stays the role cue; on a helper's compact row it moves inline. No new icon set: the chip already names the role, and kinds (supervisor, task, helper) are not a protocol notion.
- **Folding.** A parent at depth ≥ 1 (its children are helpers) starts folded. A root still starts open up to three children (0074). The user's choice wins. A status never opens or closes a fold: `needs you` is partly guessed from output and flickers, and a fold that followed it would move rows under the pointer (and hide the row whose question was just answered). The bubbled dot says something below needs you; → opens it.
- **No clicks while filtering.** A filter holds every branch open, so a click on a disclosure triangle then does nothing (the arrows already did nothing, 0172); otherwise it would save a fold the user cannot see.
- **Choices persist.** What the user opened or folded is saved per target in `gui-state.toml` (`[tree_disclosure.<target>]`, `open` and `closed` id lists), loaded at launch and on a target switch. Ids no longer listed are dropped at the next change, so the file does not grow with history. A malformed entry is dropped, as for the other per-target state.
- **Bubbled status.** A folded parent shows, after its `▸ N`, a small dot in the colour of the most urgent status below it, at any depth: needs you, then failed, working, idle, done. The tooltip names it ("Show its 2 children (Failed below)"). An open parent shows none: its children show their own.
- **Keys.** ← and → are unchanged (0172): → opens a folded parent, ← folds it or goes to the parent. The toggle now takes what is drawn (open or not) rather than the child count, since the default depends on depth and status.
- **Graph view.** The graph already draws the tree as edges between cards (0073) and lights them for messages (0164); it is unchanged here. Folding finished helpers into their parent card is 0194's.

## Consequences

- A newly spawned helper starts folded under its task agent, so its new-child highlight (0079) shows only once the parent is opened; the parent's `▸ N` count grows instead.
- Lighting a sidebar guide when a message flows along it (as the graph does, 0164) is left for later: the sidebar would need the message edges per frame.
- Perf not measured (`PERF_CI` off, [0041](0041-perf-ci-switch.md)). The walk that finds a folded parent's most urgent status runs only for folded parents and reuses one scratch stack per `arrange` call; `arrange` itself still runs every frame (#227).
