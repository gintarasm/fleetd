# 0141 — The `Data` action outcome

**Status:** accepted · 2026-11-29 (issue #208, Projects workstream A)

**Amends:** [0092](0092-workflow-host-and-run-action.md)'s action results. Part of [the projects spec](../superpowers/specs/2026-11-29-projects-design.md) §1.

## Context

An action answers `ActionDone { message }`, `Spawned`, a `View` (diff, table, text) or an overridable `Refused`. All of them are for showing to a person. A client that must *read* an action's answer, such as the GUI and CLI reading `projects.ls` to place agents in projects, would have to parse a table's cells or a message, which ties them to its wording.

## Decision

- `ActionResult.outcome` gains `ActionData data = 5`, `message ActionData { string json = 1; }`: one JSON document whose schema the workflow defines and documents. Any workflow may answer it; it carries no project (or other) concept into the protocol.
- `projects.ls` answers `{"projects":[{"name":…,"folders":[…],"default_folder":…,"aliases":[…]}]}` ([0140](0140-projects-workflow.md)).
- **CLI:** `fleet action run` pretty-prints the JSON; with `--json` it prints the document exactly as the workflow wrote it (not wrapped in `{"data": …}`, so `| jq .projects` works). `outcome_json` (used by other commands' `--json`) wraps it as `{"data": <document>}`.
- **GUI:** Run Action… opens a `Data` answer like a view, as its JSON text. Clients that know an action parse its document instead.
- The registry passes it through unchanged; the daemon's role-spawn path treats it as "started no agent", as it does a `View`.

## Consequences

- One additive proto field; older clients see an unknown oneof field and an empty outcome (they report "the action answered nothing").
- A workflow's `Data` schema is its interface: it changes only additively, as action names and params do.
- Tests: `fleet-cli` `cli_prints_data_outcome_as_json`; the projects workflow's `projects.ls` tests.
