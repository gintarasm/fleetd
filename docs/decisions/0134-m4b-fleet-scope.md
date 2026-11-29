# 0134 — M4b: the `manages = "fleet"` reach

**Status:** accepted · 2026-11-29 (issue #197, M4b workstream C)

**Implements:** [0130](0130-roles-v1.md) §4 (`manages`) and [0131](0131-m4b-roles.md)'s scope decision, as [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md) §5 lays it out. It widens the M3 scope of [0033](0033-satellite-milestone.md), [0034](0034-agent-communication.md) and [0072](0072-agent-identity-by-session.md) by one branch and does not re-decide them.

## Context

M3 scopes an agent to its descendants, `D(a)`. The overseer role (`manages = "fleet"`) must reach every agent on the daemon, but no more than that. It must not reach the user's own terminals, itself, or anything the user alone may do. Workstream B stores roles (`agent_roles`, schema 14) and sets the reach from them. This workstream builds the reach and every check that uses it, before B lands.

## Decision

- **`fleet_node::scope::Reach { Descendants, Fleet }`**, with `Descendants` as the default. `Tree::reachable(a, reach)` and `Tree::reaches(a, reach, id)` give `D(a)` for `Descendants`. For `Fleet` they give every agent the tree knows (exited ones included) except `a` itself and the user's root shells (`kind=shell` with no parent, 0072 as amended). `Tree` now records its members and which of them are root shells when it is built, from the labels it already reads.
- **`Node::reach(a)`** returns the agent's reach. Until B stores roles it returns `Descendants` for every agent. Tests set `Fleet` with `Node::set_reach_for_test`, which exists only under `cfg(test)` or the crate's `test-hooks` feature. fleet-node turns that feature on for its own tests (a self dev-dependency, as fleet-gui does) and fleetd turns it on in its dev-dependencies. No release build has it.
- **The handshake reads the reach** with the caller: `scope::identify` returns `(Caller, Reach)`, and `Scope::new` keeps it in `View`. `Caller` itself does not change. The node's checks that take a `Caller` (`list_for`, `forget_by`, the mailbox's recipient check, broadcast filter and `is_target`, and `NodeHost::set_labels`) call `Node::reach` themselves. The reach is fixed for an agent's life, so reading it again gives the same answer as the handshake's. This keeps every `Caller` match site unchanged, B's included.
- **Every `D(a)` check asks `reaches` / `reachable`**, at the call sites in spec §5's table, except the broadcast filter (below).
- **`Scope`'s cache** keeps caching answers per id, with two changes:
  - **Root shells can change.** The user's `SetLabels` may add or drop `kind=shell`, so whether an agent is a root shell is not fixed at spawn (the spec assumed it was). `Node::set_labels` bumps a labels epoch (`Node::labels_epoch`, one atomic). A `Fleet` view records the epoch it read before its last tree read, and re-reads the tree when the epoch has moved. A relabelled agent therefore leaves or enters the reach at its next check, as the node-side checks (which read the tree each time) already did. `Descendants` answers do not depend on `kind`, because a root shell is never anyone's descendant, so they skip the epoch.
  - **A no is cached only for agents the tree has.** Before, an id asked about before it existed was cached as "no" for the connection's life, so an agent that asked about an id and then spawned it was refused on it until it reconnected. Now an id the tree does not have (not spawned yet, or forgotten) keeps whatever it had, and a forgotten agent keeps its last answer for the removal event. This applies to both reaches.
- **Refusal wording:** for a `Fleet` caller, `forbidden: agent N is not in agent a's reach` (from `refusal`, the mailbox and `NodeHost::set_labels`). `Descendants` callers keep M3's wording word for word.
- **Broadcast stays in the subtree.** This amends the spec's "`--label` selects within the reach". A selector only narrows. `--children`, `--descendants` and `--label` (which is `BROADCAST_DESCENDANTS` with a selector on the wire) never leave the caller's children or descendants, `Fleet` callers included. A fleet-wide broadcast would need its own kind in the proto, which M4b does not add. A `Fleet` agent writes to other agents by id. The CLI help and the proto comments say so.
- **Still refused for `Fleet`** (unchanged `refusal` rows, now with tests): `SetLabels` (every agent, overseer included), approving spawns, answering questions, reading fleetd's log, restarting the daemon, the node primitives, searching all output, the message-edge list, and the user-only git-worktree params and actions (`--force`, `prune`). `spawnable_by` is B's.
- **Unchanged code, wider answers:** the event forwarders (exits, removals, activity, reports, refused spawns) and lease release ask `Scope`. Workflow `agent` params widen through `list_for`.
- **Restart quotas (spec behaviour, recorded here):** `admit_spawn_owned` counts a restart of a non-descendant under that agent's own parent. A root agent has no parent, so restarting one the user started counts against the **overseer's own** `max_children` and depth. An overseer that restarts many user-started roots can hit its own `max_children` while its real children are few. This is left as the spec has it: quotas only bound agents, and the user can raise `max_children`.
- **Safety checks see everyone.** git-worktree's "an agent is running inside" check (archive and prune) used the caller-scoped `list_agents`, so it never saw the user's root shells or another's agents. A `Fleet` overseer could then archive a worktree a user's terminal sits in. A new `Host::running_agents` lists every running agent on the node, whatever the caller's scope, stripped to id, state, cwd, `name` and the workflow's own prefix. The check uses it for every caller. It names only the agents the caller can list and counts the rest as "outside your scope".
- **Other nodes:** `Fleet` means this daemon's agents until M6 (0131, answer 2).

## Consequences

- When B makes `Node::reach` read `agent_roles.manages`, every check above follows with no further change. B may keep or drop the test setter.
- A `Descendants` agent behaves exactly as in M3. The M3 suites run unchanged, and the new tests compare `reachable`/`reaches` with `descendants`/`is_descendant` for `Descendants`.
- Tests:
  - `fleet-node/src/scope.rs`: the tree.
  - `fleet-node/tests/reach.rs`: list, forget, message by id, broadcasts staying in the subtree, wait.
  - `fleetd/src/scope.rs`: refusals, the "still cannot" list, root shells and self, a relabelled root shell, an id asked about before its spawn, cache stability, refused-spawn events.
  - `fleetd/src/server.rs`: a `Fleet` connection observes, attaches, types into, resizes, reads the history of, kills, restarts and forgets a user's agent, and is refused on a root shell. It gets activity, reports, exits and removals (with `replaced_by`) of agents it did not spawn, never a root shell's, a restarted one included. Its spawn gets `fleet.parent`, waits for approval, and is held to its quota.
  - `fleetd/src/server/lease.rs`: lease holders in reach.
  - `fleetd/src/server/action.rs`: workflow `agent` params and `set_labels`, git-worktree's `--force` and `prune`, `running_agents`.
  - `fleet-workflow`: archive refused with a running agent outside the caller's scope.
- Perf not measured (`PERF_CI` off). A tree read now also records members and root shells, which is one set insert and one label check per agent. A `Scope` read also caches each member's "no". A `Fleet` check loads one atomic. `Node::reach` is a constant until B, and B's table read happens once per request that needs it. Archive and prune list the node once more.
