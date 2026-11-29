# 0134 — M4b: the `manages = "fleet"` reach

**Status:** accepted · 2026-11-29 (issue #197, M4b workstream C)

**Implements:** [0130](0130-roles-v1.md) §4 (`manages`) and [0131](0131-m4b-roles.md)'s scope decision, as [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md) §5 lays it out. It widens the M3 scope of [0033](0033-satellite-milestone.md), [0034](0034-agent-communication.md) and [0072](0072-agent-identity-by-session.md) by one branch and does not re-decide them.

## Context

M3 scopes an agent to its descendants, `D(a)`. The overseer role (`manages = "fleet"`) must reach every agent on the daemon, but no more than that. It must not reach the user's own terminals, itself, or anything the user alone may do. Workstream B stores roles (`agent_roles`, schema 14) and sets the reach from them. This workstream builds the reach and every check that uses it, before B lands.

## Decision

- **`fleet_node::scope::Reach { Descendants, Fleet }`**, with `Descendants` as the default. `Tree::reachable(a, reach)` and `Tree::reaches(a, reach, id)` give `D(a)` for `Descendants`. For `Fleet` they give every agent the tree knows (exited ones included) except `a` itself and the user's root shells (`kind=shell` with no parent, 0072 as amended). `Tree` now records its members and which of them are root shells when it is built, from the labels it already reads.
- **`Node::reach(a)`** returns the agent's reach. Until B stores roles it returns `Descendants` for every agent. Tests set `Fleet` with `Node::set_reach_for_test`, which exists only under `cfg(test)` or the crate's `test-hooks` feature. fleet-node turns that feature on for its own tests (a self dev-dependency, as fleet-gui does) and fleetd turns it on in its dev-dependencies. No release build has it.
- **The handshake reads the reach** with the caller: `scope::identify` returns `(Caller, Reach)`, and `Scope::new` keeps it in `View`. `Caller` itself does not change. The node's checks that take a `Caller` (`list_for`, `forget_by`, the mailbox's recipient check, broadcast filter and `is_target`, and `NodeHost::set_labels`) call `Node::reach` themselves. The reach is fixed for an agent's life, so reading it again gives the same answer as the handshake's. This keeps every `Caller` match site unchanged, B's included.
- **Every `D(a)` check asks `reaches` / `reachable`**, at exactly the call sites in spec §5's table. `Scope`'s cache logic is unchanged. For `Fleet`, an id's answer never changes either: root-shell-ness is fixed at spawn, and the agent is never in its own reach. A miss (an agent spawned since) still re-reads the tree.
- **Refusal wording:** for a `Fleet` caller, `forbidden: agent N is not in agent a's reach` (from `refusal`, the mailbox and `NodeHost::set_labels`). `Descendants` callers keep M3's wording word for word.
- **Broadcast:** a broadcast with a label selector (`fleet message --label k=v`) selects within the reach. `--children` and a bare `--descendants` keep their literal meaning. On the wire, `--label` is `BROADCAST_DESCENDANTS` with a selector, and so is `--descendants --label`. The proto cannot tell the two apart, so from a `Fleet` caller both select within the reach. That is the reading of "`--label` selects within the reach" the protocol allows without a new field, and workstream A owns the M4b proto.
- **Still refused for `Fleet`** (unchanged `refusal` rows, now with tests): `SetLabels` (every agent, overseer included), approving spawns, answering questions, reading fleetd's log, restarting the daemon, the node primitives, searching all output, the message-edge list, and the user-only git-worktree params and actions (`--force`, `prune`). `spawnable_by` is B's.
- **Unchanged code, wider answers:** the event forwarders (exits, removals, activity, reports, refused spawns) and lease release ask `Scope`. `admit_spawn_owned` still counts a restart of a non-descendant under that agent's own parent, or under the restarter for a root. Workflow `agent` params widen through `list_for`.
- **Other nodes:** `Fleet` means this daemon's agents until M6 (0131, answer 2).

## Consequences

- When B makes `Node::reach` read `agent_roles.manages`, every check above follows with no further change. B may keep or drop the test setter.
- A `Descendants` agent behaves exactly as in M3. The M3 suites run unchanged, and the new tests compare `reachable`/`reaches` with `descendants`/`is_descendant` for `Descendants`.
- Tests: `fleet-node/src/scope.rs` (the tree), `fleet-node/tests/reach.rs` (list, forget, message, broadcast, wait), `fleetd/src/scope.rs` (refusals, the "still cannot" list, root shells and self, cache stability, refused-spawn events), `fleetd/src/server.rs` (a `Fleet` connection kills a user's agent, gets its exit event, restarts it and forgets the successor), and `fleetd/src/server/action.rs` (workflow `agent` params and `set_labels`, git-worktree's `--force` and `prune`).
- Perf not measured (`PERF_CI` off). A tree read now also records members and root shells, which is one set insert and one label check per agent. `Node::reach` is a constant until B; B's table read happens once per request that needs it.
