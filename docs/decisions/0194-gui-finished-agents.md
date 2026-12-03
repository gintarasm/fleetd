# 0194 — GUI: finished agents fold into a Finished list

**Status:** accepted · 2026-12-03 (issue #317, with the owner's design comment). Builds on the sidebar tree and folds of [0074](0074-sidebar-tree-and-fleet-tree.md) and [0192](0192-gui-sidebar-tree-guides-and-folds.md), the statuses of [0042](0042-gui-agent-status.md) and [0075](0075-fleet-report-and-inferred-status.md), `ends_on_done` ([0175](0175-role-ends-on-done.md)), the peek ([0103](0103-gui-peek.md)) and Remove Exited ([0070](0070-remove-exited-agents.md)).

## Context

A supervisor session spawns dozens of short-lived agents. Their rows and panes stayed until the user removed them, so the live ones were hard to find. The owner's direction: finished agents stay visible, without the clutter. One compact line per finished agent with what it produced; failures stay prominent; a clean `done` folds away quietly.

## Decision

### How an agent finished

`core::finished::finish_of` reads the facts the GUI already has:

- **Clean:** it reported `done` (`fleet report done`), whatever its exit code. An `ends_on_done` agent is stopped by fleetd and exits with code 1 (0175); its done report is what counts. A shell that exited 0 is clean too.
- **Unreported:** it exited 0 without a done report. It may have produced nothing.
- **Failed:** it reported `error`, exited non-zero without a done report, or is lost.

### Sidebar: rows fold into a Finished list

- **What folds:** an ended agent whose finish is clean, or failed/unreported and dismissed, and whose whole subtree has ended quietly too. A parent stays in the tree while anything below it runs or is badged (as Clear exited keeps ended parents, 0074). This is decided over every agent shown, not per sidebar group: a task agent in its own worktree sits in another group than its supervisor (grouping by folder), and its helpers count all the same.
- **Where a finish is listed:** in the Finished list of its owner's group (the live agent that spawned it), else its own group. So a supervisor's worktree tasks are listed together under the supervisor, and a group left with only folded agents disappears instead of showing an empty header.
- **Badged failures stay.** A failed or unreported agent keeps its row in the tree, with its red (failed) or amber (unreported) status, and the row gets a **Dismiss** button (✓) beside Restart and Remove. Dismissed ids are saved per target in `gui-state.toml` (`dismissed_finished`) and ids no longer listed are pruned at the next dismiss. A folded parent's bubbled dot (0192) shows a failure below it.
- **The Finished list** sits at the bottom of each sidebar group: a header `Finished (N)` (folded by default; opened groups are saved per target, `finished_open`) with a **Clear** button: Remove Exited Agents with its confirmation, which takes every removable ended agent of the target (0074), badged ones included, as the titlebar's Clear exited does. Open, it lists one compact line per finished agent, under the live agent that spawned it: an owner line (`task-2 · 3 finished`), then the entries, newest first. A finished agent whose parent finished too sits under it (`▸ 2`, folded unless opened, using the tree's saved choices), so a finished helper never gets its own top-level line. An entry shows its mark, name, role, how long ago it ended, and its last report's note; the first link in the note (a PR URL) is clickable. The link shows short (`repo#N` for a GitHub pull request or issue), then the rest of the note.
- **On demand:** a click on an entry opens the peek (0103) on it: read-only, transient, closed by Escape or a click outside. No pane or tab is made.
- **Retention:** the list shows top entries that ended within the last 24 hours, at most 50 per group, newest first; older ones age out of the view. The agents and their history stay until removed (Clear, `fleet rm`); forgetting is never automatic.
- **Filters show everything.** While a status filter or text is set, nothing folds: the tree shows every match, as before, so the Exited filter still lists every ended agent.

### Panes, toasts and the graph

- **Panes close after a clean finish.** When an agent finishes cleanly, panes showing it close after a 5 second grace, except the focused pane of the shown tab (the user is looking at it). ⌘⇧T reopens them. A failed or unreported finish never closes a pane.
- **Quiet exit.** A clean finish shows no exit toast. A failed or unreported one keeps its toast with Restart (unchanged). The opt-in celebration still needs exit code 0.
- **Graph.** Folded agents leave the graph too; the card of the agent that spawned them shows `✓ N finished` (the finishes the list keeps: the last 24 hours), and a click on that card opens it as before. A folded tree with no live owner is not drawn (it is in the sidebar's Finished list). While the graph's `/` filter has text, nothing folds, as in the sidebar.
- **Keys.** When the agent the arrows start from has folded away (the focused pane still shows it), ↑/↓ step from its place under the agent that spawned it, not from the list's ends (0172).

### Settings

Under Agents › Finished agents, three switches (`[gui]` keys, each resettable):

- `fold_finished` (on): finished agents fold into the Finished list. Off: every row stays, as before.
- `keep_failed` (on): failed and unreported finishes keep their row until dismissed. Off: they fold too (still shown red in the list).
- `close_finished_panes` (on): panes of cleanly finished agents close after the grace.

## Consequences

- An agent that never reports and exits 0 (a plain `claude` the user started) stays badged as unreported until dismissed; turning `keep_failed` off folds it.
- The daemon side (`fleet rm --exited` on a timer) is not done: it forgets history and is a separate decision.
- Perf not measured (`PERF_CI` off, [0041](0041-perf-ci-switch.md)). What folds is computed once per sidebar build over the shown agents (one tree and one bottom-up pass; nothing when no agent has ended or folding is off), with the groups, which are still rebuilt every frame (#227). Live rows are arranged in place (`arrange_except`), not copied; a closed Finished list makes only its count, no entries. The graph computes the same folds in its layout refresh.
- A ⌘/⇧ selection may still hold an agent that folds later; Kill/Remove Selected then act on it though its row is gone (as for rows in a collapsed group).
