# 0142 — `manages = "project"`: an overseer scoped to its project

**Status:** accepted · 2026-11-29 (issue #209, Projects workstream S)

**Implements:** [the projects spec](../superpowers/specs/2026-11-29-projects-design.md) §2b. It adds one branch to [0134](0134-m4b-fleet-scope.md)'s reach and carries over the rules of [0130](0130-roles-v1.md) §4, [0131](0131-m4b-roles.md) and [0133](0133-spawning-a-role.md) for `"fleet"`. It does not re-decide them.

## Context

The user wants an overseer per project: one that acts on every agent of its own project, not the whole fleet. A project is a workflow's concept (ADR 0140); the core knows only the `project` label (0025), which every agent of a project carries and its descendants inherit (`child_labels` refuses a different value).

## Decision

- **Roles.** `manages` takes `"descendants"`, `"project"` or `"fleet"`; anything else is a load error naming the three. `"project"` loads only in a **user-side** role (`project roles cannot set manages = "project"`) whose `spawnable_by` is **not `"any"`** (the default `"any"` included): `["user"]`, or a list of `"user"` and user-side role names. A broken role manages nothing (0133), so it lists as `descendants`. `fleet role show` and `--json` print `project`; saving a role writes `manages = "project"`. Proto: `ROLE_MANAGES_PROJECT = 2`.
- **Restarts never widen.** `Manages` is ordered descendants < project < fleet. A rebuild refuses a role that now manages more than its snapshot (`now manages its project (it was started with descendants)`, `now manages the fleet (it was started with its project)`); narrowing is fine. A snapshot fallback keeps `project` only while the current role is error-free, user-side and still manages `project` or `fleet`; otherwise it drops to `descendants` and the note says `without manages = "project"`. A `fleet` snapshot whose role now grants only `project` drops to `descendants` (fail closed; the user restarts it from the role to get `project`).
- **`fleet_node::scope::Reach::Project(String)`**, the label value. `Reach` is no longer `Copy`; `Tree::reachable` / `reaches` take `&Reach`. `Tree` records each member's `project` value (`scope::PROJECT_LABEL`) when built. `Project(v)` reaches what `Fleet` reaches (every member but `a` itself and the user's root shells) whose `project` label is exactly `v` (`a-b` never matches `a`).
- **`Node::reach(a)`** gives `Project(v)` only for a **root** agent (no `fleet.parent`) whose role row says `project` and whose own `project` label is a non-empty `v`; otherwise `Descendants`. A role agent spawned by another agent (allowed when `spawnable_by` names the caller's user-side role) is never a root, so it never gets the project reach. Unlike `Fleet`, `v` is the agent's label **now**: the user's `SetLabels` may move or unlabel the overseer.
- **`Scope` follows labels.** A view whose handshake gave `Project` re-reads `Node::reach` with the tree whenever the labels epoch (0134) has moved, and drops its cached answers when the reach changed. So the user relabelling a target, a root shell or the overseer itself takes effect at the overseer's next check. A view whose handshake gave `Descendants` (no project label then) stays so until it reconnects; every `fleet` CLI call is a new connection.
- **Unchanged from `"fleet"`:** agents never `SetLabels` (so an overseer cannot move agents between projects or into its own); spawning stays descendant-scoped and children inherit `project`; broadcasts stay in the caller's subtree (0134); the user-only requests stay refused; refusals read `agent N is not in agent a's reach`. Every check that takes a `Caller` reads `Node::reach`, so listing, forget, messaging by id, waits, workflow `agent` params and `NodeHost::set_labels` follow with no new branch beyond the wording.
- **Limit carried over:** like a relabelled root shell under `Fleet`, an attach opened before a relabel keeps streaming until it is detached; output is not re-checked per frame (no new work on the PTY path). Every new attach, input, history read, wait, message and kill is checked.

## Consequences

- The core compares one label value and never learns what a project is; deleting or renaming a project in the workflow changes nothing here.
- `manages = "fleet"` stays for a global overseer.
