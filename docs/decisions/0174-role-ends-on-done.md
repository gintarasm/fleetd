# 0174 — `ends_on_done`: a role's agent stops when it reports done

**Status:** accepted · 2026-12-01 (issue #289; umbrella #281, macro agents)

**Builds on:** [0075](0075-fleet-report-and-inferred-status.md) (`fleet report`), [0076](0076-mailbox-exit-reports-wait.md) (mailbox, exit reports), [0130](0130-roles-v1.md), [0131](0131-m4b-roles.md), [0133](0133-spawning-a-role.md) (roles, snapshots, restart), [0170](0170-role-models.md). The issue named this ADR 0171; that number went to the GUI toasts ([0171](0171-gui-message-toasts.md)) first, so it is 0174, inside the 0170–0179 block reserved for macro agents.

## Context

In the pilot, a pr-watcher reported `done` but stayed open and idle. Relying on every parent to `fleet kill` its helpers is fragile: a parent that crashes leaves them idle for good. The user chose a role key (option 3 of the issue).

## Decision

- **The key:** `ends_on_done = true | false` in a role file, default `false`. Anything but a boolean is a load error (`ends_on_done must be true or false`). A project role may set it too: an agent stopping itself grants no power. `SaveRole` writes it last, only when true. Proto: `RoleSpec.ends_on_done` (16).
- **Which roles set it is the user's choice.** fleetd does not refuse it for a supervisor or task role; the role files decide.
- **What ends the agent:** a `fleet report done` or `fleet report error` (it cannot go on after an error either). `working` and `waiting` never do. A question (`waiting`) never does.
- **Order:** `Node::report` stores the report, announces it, posts the parent's `status` message (ADR 0076's `status_changed`), and only then calls `Node::kill` (SIGHUP + SIGTERM to the process group, SIGKILL after the grace, ADR 0071). So the parent never loses the result: it is in the store and in its mailbox before any signal is sent. A report that repeats the previous one posts no new message (the one-per-change rule), and still ends the agent.
- **The `fleet report` process itself** is in the agent's process group and may be signalled before it reads its `Ack`. That is accepted: the report was stored before the kill, and the agent is ending anyway.
- **Which value counts:** the agent's **role snapshot** (`snapshot.role.spec.ends_on_done`), read at report time, not the role file as it is now. An agent without a role, or a snapshot written before this key (field absent), reads as `false` (`roles::ends_on_done`).
- **The exit report:** when an agent whose snapshot sets the key exits with `done` or `error` as its last report, the parent's `exit` message reads `ended on done (stopped by fleetd; exited with code 143)` (or `ended on error …`) instead of `exited with code N` (143 is an example: the code is whatever the signal left). The `exit_code` field keeps the real code, so `fleet wait --state exited` and scripts see the same facts. It is decided from the store (the report columns and the snapshot row), so it also holds when the exit is seen by a daemon after a restart.
- **Restart** keeps it: the key is in the role spec, which is in the snapshot. A restart rebuilt from the current role takes the role's current value (as for every other key, ADR 0133); one that falls back to the snapshot keeps the old one.
- **Shown:** `fleet role show <role>` and `fleet role show --agent <id>` print `ends on done: yes (stopped once it reports done or error)` when set; the JSON has `spec.ends_on_done`. The approval card: `PendingSpawn.ends_on_done` (11), and `fleet pending` prints `role watcher, ends on done` (JSON `ends_on_done`). The GUI is not changed here (UI3 and #280 own it); it compiles unchanged, and its card does not show the key yet.

## Consequences

- An agent's own scope is unchanged: it stops itself, which it may.
- The GUI's exit notification still sees an exit with the signal's code; the mailbox body is what says it ended on done. Showing that in the GUI is left to #280.
- Perf not measured (`PERF_CI` off, [0041](0041-perf-ci-switch.md)). A done or error report reads one snapshot row; an exit reads the reported state and, when it is done or error, the snapshot row. Nothing on the output path.
