# 0136 — M4b: an agent may read its own role

**Status:** accepted · 2026-11-29 (issue #200, M4b workstream E)

**Amends:** [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md) §2 and §5, and [0132](0132-role-files-and-loader.md)'s scope row for `ShowRole { agent_id }`.

## Context

The spec contradicts itself. §8 has the agent skill say that `fleet role show --agent $FLEET_AGENT_ID` tells an agent its own role. §2 and §5 say that `ShowRole { agent_id }` needs the agent in the caller's reach, and a reach never includes the agent itself ([0134](0134-m4b-fleet-scope.md)). The merged daemon therefore refused the skill's command with `forbidden:`. Workstream E's end-to-end test found this. The overseer of the M4b run chose to allow it.

## Decision

- An agent may send `ShowRole { agent_id }` with **its own** id, whatever its reach. Any other id must still be in reach.
- Nothing else changes. A reach still excludes the agent itself, so every request that acts on an agent (kill, restart, input, history and the rest) is still refused on itself. `ls` and `tree` still do not list it.
- **By name does not work for itself:** `fleet role show --agent <name>` finds the id in the agent's own `ls`, which does not list it. The skill gives the form with `$FLEET_AGENT_ID`.

## Consequences

- The request only reads. The reply is what the agent was started with (it already has the instructions, the prompt and the vars) and the role as it resolves from its folder, which `ShowRole` by name already gives any agent.
- Tests: `fleetd/src/scope.rs` (itself allowed for both reaches, others out of reach refused) and the end-to-end test in `fleet-cli/tests/scope.rs`.
