# 0195 — Waiting is not "needs you": only a question flags the user

**Status:** accepted · 2026-12-03 (issue [#326](https://github.com/gintarasm/fleetd/issues/326))

**Builds on:** [0042](0042-gui-agent-status.md) (status at a glance), [0075](0075-fleet-report-and-inferred-status.md) (a report beats the guess), [0078](0078-questions.md) (questions), [0100](0100-next-agent-that-needs-you.md) ("Next agent that needs you").

## Context

The GUI mapped every `fleet report waiting` to **Needs you**: the Dock badge, a notification, the attention accent on the graph card and a place in ⌘J's queue. But agents report `waiting` for whatever blocks them, as the fleet skill told them to: CI, a child agent, a PR watcher, a locked screen. Agents 203/204 reported `waiting "screenshots queued: waiting for the screen to be unlocked"` and both were flagged, though nothing was for the user to do.

## Options

1. **Protocol:** `fleet report waiting --on user|agent|external`, a new `ReportStatus` field, schema and CLI change; old reports default to one of them.
2. **GUI only:** a `waiting` report needs the user exactly when it carries an open question (ADR 0078). A question already exists for "the user must act", may have no choices (the user replies in words), is shown with Reply…, and is closed by the answer or the next report.

## Decision

**GUI only (option 2).** The question *is* the "addressed to the user" marker; a second one would let the two disagree (a `--on user` report with no question gives the user nothing to answer).

- `fleet_proto::status::AgentStatus` gains **`Waiting`**: the agent reported `waiting` with no question. It is never inferred; only `core::status::reported_status` produces it. A `waiting` report with a question stays **NeedsYou**.
- `Waiting` is calm: a solid dot in the secondary text colour (not the warning colour), tooltip "Waiting (reported)". The sidebar row and graph card show **"Waiting: <note>"** in place of the last output line (the report's message, control characters dropped and whitespace collapsed; with an empty note, the last line, cleaned the same way). It is not counted for the Dock badge or the menu-bar count, raises no notification, gets no card accent, is not in ⌘J's queue or the "Needs you" filter, and a notification already shown for the agent is withdrawn when it moves from NeedsYou to Waiting (the existing `withdrawals` rule).
- A report still beats a bell (0075). Agent CLIs ring at the end of every turn, so letting a bell override `Waiting` would bring the false alarm back. For the same reason a `Waiting` row gets no bell tint in the sidebar (`core::status::bell_tint`).
- `Waiting` refreshes a shown diff like NeedsYou does (the agent stopped working).
- **Stale reports.** Unchanged and already right: any later report replaces the waiting one and closes its question; answering reports the agent `working` (0078); an ended agent's report does not count (0075).
- **Old reports keep working.** No protocol, schema or CLI change. An old agent's plain `waiting` now shows calmly; one that asked a question still needs you. The node's `fleet wait --state waiting` and the mailbox are unchanged: a parent still wakes on any `waiting`.
- **Skill.** `crates/fleet-cli/skill/SKILL.md` says a plain `waiting` is calm and that an agent needing the user must ask with `--question` (choices optional); the long-context restart request becomes a question.

## Consequences

- An agent that needs the user but reports a plain `waiting` (old instructions) is no longer flagged. The skill and role instructions now say to ask; the user's own role files under `~/.fleet/roles/` (the supervisor's "please restart me" handoff) need the same change, which agents may not make.
- **A stale `waiting` hides a later prompt.** An agent that reported `waiting "child running"`, was woken and works on without reporting `working`, then stops at a CLI permission prompt, still shows the calm "Waiting: child running": no badge or notification. (Before, the stale report showed Needs you by accident.) Letting an inferred prompt beat `Waiting` was rejected: an agent that reported waiting sits at its CLI's idle prompt, which the heuristic cannot tell from a permission prompt, so it would undo the fix. Instead the skill tells agents to report `working` when they resume. A later report of any kind fixes the row.
- One more `AgentStatus` variant; the node never produces it. Nothing new runs per frame: the status is computed where it was, and the row's text is one `format!` only for a waiting row instead of `preview_line`.
- Perf not measured (PERF_CI off).
