# 0175 — `ends_on_done`: a role's agent stops when it reports done

**Status:** accepted · 2026-12-01 (issue #289; umbrella #281, macro agents)

**Builds on:** [0075](0075-fleet-report-and-inferred-status.md) (`fleet report`), [0076](0076-mailbox-exit-reports-wait.md) (mailbox, exit reports), [0071](0071-kill-escalates-and-shells-are-not-agents.md) (kill), [0130](0130-roles-v1.md), [0131](0131-m4b-roles.md), [0133](0133-spawning-a-role.md) (roles, snapshots, restart), [0170](0170-role-models.md). The issue named this ADR 0171; 0171–0174 went to UI Improvements 3 first, so it is 0175, inside the 0170–0179 block reserved for macro agents.

## Context

In the pilot, a pr-watcher reported `done` but stayed open and idle. Relying on every parent to `fleet kill` its helpers is fragile: a parent that crashes leaves them idle for good. The user chose a role key (option 3 of the issue).

## Decision

### The key

- `ends_on_done = true | false` in a role file, default `false`. Anything but a boolean is a load error (`ends_on_done must be true or false`). A project role may set it too: an agent stopping itself grants no power. `SaveRole` writes it last, only when true. Proto: `RoleSpec.ends_on_done` (16).
- **Which roles set it is the user's choice.** fleetd does not refuse it for a supervisor or task role; the role files decide.

### The contract for an agent of such a role

**Message the parent first, report done last.** `fleet report done` (or `error`) is the agent's last act: once it is stored, the agent is stopped, so anything after it never runs. A verdict for the parent goes out with `fleet message parent "…"` **before** the report; it is then in the parent's mailbox, and stays there after the stop. The skill (PR #288) and the user's role files say this; the end-to-end test sends a message, then reports done, and finds both in the parent's mailbox after the stop.

### What ends the agent, and when

- A `fleet report done` or `fleet report error` (it cannot go on after an error either). `working` and `waiting` never do, with or without a question.
- **Which value counts:** the agent's **role snapshot** (`snapshot.role.spec.ends_on_done`), read at report time, not the role file as it is now. An agent without a role, or a snapshot stored before this key (field absent), reads as `false` (`roles::ends_on_done`).
- **Order:** `Node::report` stores the report, announces it and posts the parent's `status` message (ADR 0076's `status_changed`), and only then stops the agent as `Node::kill` does (SIGHUP and SIGTERM to the process group, SIGKILL after the grace). The parent never loses the result: it is in the store and in its mailbox before any signal is sent. A report that repeats the previous one posts no new message (one per change), and still ends the agent.
- **The stop never fails the report.** The report is stored by then; a failed stop is logged, not returned.
- **A report before the agent is live.** An agent can report between its row being stored and its registration as live (the window in which its process starts). Then the stop is queued (`Agents::end_when_live`) and sent as soon as the agent is registered, in the same lock that registers it, so it cannot be missed.
- **A daemon replaced in between.** If a handoff (daemon restart) comes after the report is stored and before the stop is sent, the successor sweeps the agents it adopted: any whose stored report is done or error and whose snapshot sets the key is stopped (`Node::end_reported`). A daemon that stops without a handoff ends all its agents anyway.
- **The `fleet report` process itself** is in the agent's process group and may be signalled before it reads its `Ack`. That is accepted: the report was stored before the stop, and the agent is ending anyway.

### The exit report

- When fleetd sends the stop, it marks the agent (`Agents::stopped_on`, with the state). The exit that follows posts `ended on done (stopped by fleetd; exited with code 1)` (or `ended on error …`) to the parent instead of `exited with code N`.
- **The code is 1:** the agent dies of a signal (normally SIGHUP, sent first), and fleetd records any death by a signal as exit code 1 (portable-pty's encoding, which adopted agents follow, ADR 0071). The `exit_code` field keeps that real code, so `fleet wait --state exited` and scripts see the same facts as before.
- **Only a stop fleetd sent says so.** An agent that exits on its own, or that someone else kills, gets the plain `exited with code N`, whatever its last report was. The mark is in memory: after a handoff, the successor's sweep sets it again for the agents it stops.

### Restart, show, approval

- **Restart** keeps it: the key is in the role spec, which is in the snapshot. A restart rebuilt from the current role takes the role's **current** value (as for every other key, ADR 0133), so a role that dropped the key restarts its agents without it. A restart that falls back to the snapshot (the role is gone or broken) keeps the old value.
- **Shown:** `fleet role show <role>` and `fleet role show --agent <id>` print `ends on done: yes (stopped once it reports done or error)` when set; the JSON has `spec.ends_on_done`. The approval card: `PendingSpawn.ends_on_done` (11), and `fleet pending` prints `role watcher, ends on done` (JSON `ends_on_done`).

## Consequences

- An agent's own scope is unchanged: it stops itself, which it may.
- **Follow-ups, not done here:** `fleet ls` and a `fleet wait` that names the agent show it as exited with code 1, like any killed agent; only the exit message (which `fleet inbox` and an unnamed `fleet wait` print) says it ended on done. The GUI (UI3 and #280 own it) compiles unchanged: its approval card does not show the key and its exit notification shows code 1.
- Perf not measured (`PERF_CI` off, [0041](0041-perf-ci-switch.md)). A done or error report reads one snapshot row; an exit looks up one in-memory map entry; a handoff reads one report column per adopted agent. Nothing on the output path.
