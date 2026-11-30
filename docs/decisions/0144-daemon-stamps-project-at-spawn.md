# 0144 — The daemon stamps `project` at spawn: a workflow spawn hook

**Status:** accepted · 2026-11-30 (issue #251; design approved by the user 2026-11-30)

**Amends:** [0140](0140-projects-workflow.md)'s **Stamping** (the clients stamped `project=` with `SetLabels` after the spawn) and [0092](0092-workflow-host-and-run-action.md)'s `Workflow` trait and capabilities. **Builds on:** [0072](0072-agent-identity-by-session.md) (who the user is), [0133](0133-spawning-a-role.md) (role spawns, worktree roles), [0143](0143-gui-projects.md) (the GUI's stamping).

## Context

After a user's spawn, `fleet` and the GUI set `project=<name>` with `SetLabels` (0140, 0143). For one round trip the agent is unlabelled, and a child it starts then inherits no project. The daemon hosts the workflows, so it can place the agent before it starts. The core still must not learn what a project is (0025).

## Decision

- **A generic optional hook** `Workflow::spawn_labels(storage, spawn) -> Labels` (default: none). `SpawnContext` gives the cwd (its real path), the main checkout of its repository (`GitInfo.main_checkout`, empty when none) and the labels the agent is spawned with (the request's and its role's). The hook gets its own storage, **read-only**, and only with `storage:own`.
- **Capability `stamp:<key>`**: the hook may add exactly that label key (not a prefix). The key is a plain label key; never `fleet.*` or `name`. Like `labels:`, it is checked when the registry is built, and the host enforces it. A workflow with no `stamp:` capability is never called. A key outside its `stamp:` capabilities is dropped, as is a key the spawn already has (or an earlier workflow added), and an empty value. A hook that fails is logged and adds nothing; the spawn goes ahead.
- **The projects workflow** declares `stamp:project`. It adds `project=<name>` when the spawn has no `project` label, using `fleet_client::projects::project_for_dir`'s rules (`fleet_workflow::projects::project_for_dir`). First the project with a folder holding the cwd, then the one holding the main checkout. Paths are compared component by component; a relative path or one with `..` is inside nothing. Folders are stored as real paths and the cwd passed is a real path too.
- **When fleetd calls it:** only for the **user's** spawn of a **root** agent. The caller is `Caller::User` as `Node::resolve_caller` decides, which includes root shells and unknown or stale tokens. The new agent must have no `fleet.parent`. An agent's child inherits its parent's labels (`child_labels`) and is never stamped. **The paths:**
  - `Spawn`, attached or not.
  - `SpawnRole`, attached or not. The role's labels are already applied, so a role's `project` wins.
  - Every workflow spawn through `NodeHost::spawn`: `git-worktree.new-agent` and worktree roles. These are stamped in the folder the agent starts in (the new worktree), so the main checkout places them. The action's own `labels` win.
  - The user's `Restart`. The node restarts the agent itself, with the old labels and its role's current ones, so fleetd sets the hook's labels on the new agent in the same blocking call, right after it starts. The `Restarted` reply carries them. A restart keeps `fleet.parent`, so an agent's child restarted by the user is not stamped.
- **Cost:** the hook runs inside the spawn's own blocking call, so a spawn takes no extra task hop. It is skipped for agents, and it is skipped when no workflow could add a key the spawn lacks, so a spawn with a `project` label does no work. Otherwise it does:
  - one `canonicalize` of the cwd;
  - one read of the cwd's git files (`fleet_node::git::read_git`, never `git`);
  - the projects workflow's storage reads (the key list and the records, at most 200).

  The registry is built on first use, now possibly a spawn. Nothing changes on the PTY path, at idle or at startup. `fleet-node` is unchanged.
- **Clients keep stamping after the spawn** (`fleet_client::projects::stamp_for`, `fleet-cli`'s `stamp_spawned`, the GUI's) as the fallback for an older daemon. Against this daemon they find the `project` label and do nothing.

## Consequences

- A user's agent in a project's folder starts with its `project` label, so a child it starts at once is in the project too.
- The hook is part of the M5 workflow interface: a WASM workflow implements `spawn_labels` and declares `stamp:` the same way.
- Tests cover every spawn path (Spawn, attached, SpawnRole, a worktree role, `git-worktree.new-agent`, the user's restart). They also cover: an explicit or role `project` winning; an agent's spawn never stamped; an agent's child restarted by the user not stamped; no projects workflow or no matching project giving no label; a workflow without `stamp:project` unable to add it.
