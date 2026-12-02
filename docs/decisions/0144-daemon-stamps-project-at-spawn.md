# 0144 — The daemon stamps `project` at spawn: a workflow spawn hook

**Status:** accepted · 2026-11-30 (issue #251; the user approved the design 2026-11-30; amended after the overseer's review of PR #266, which also decided the restart rule below)

**Amends:**
- [0140](0140-projects-workflow.md)'s **Stamping**: the clients stamped `project=` with `SetLabels` after the spawn.
- [0092](0092-workflow-host-and-run-action.md)'s `Workflow` trait and capabilities.

**Builds on:**
- [0071](0071-kill-escalates-and-shells-are-not-agents.md) / [0072](0072-agent-identity-by-session.md): who the user is.
- [0133](0133-spawning-a-role.md): role spawns and worktree roles.
- [0142](0142-project-scoped-overseer.md): an overseer's reach follows the `project` label.
- [0143](0143-gui-projects.md): the GUI's stamping.

## Context

After a user's spawn, `fleet` and the GUI set `project=<name>` with `SetLabels` (0140, 0143). For one round trip the agent is unlabelled, and a child it starts then inherits no project. The daemon hosts the workflows, so it can place the agent before it starts. The core must not learn what a project is (0025).

## Decision

### The hook and its capability

- **A generic optional hook** `Workflow::spawn_labels(storage, spawn) -> Labels` (default: none).
  - `SpawnContext` gives the labels the agent is spawned with: the request's and its role's.
  - It also gives, **resolved only when the hook asks** (`SpawnPlace`), the cwd's real path and the main checkout of its repository (`GitInfo.main_checkout`, empty when none).
  - The hook gets its own storage, **read-only**, and only with `storage:own`.
- **Capability `stamp:<key>`**, an **allow-list**. The only key accepted is `project` (`manifest::STAMP_KEYS`); any other key needs a new ADR.
  - A deny-list would let `stamp:kind` turn every user agent into a root shell (`kind=shell`), the unscoped user.
  - `Registry::new` also refuses two workflows that stamp the same key, a key stamped twice, and a stamped key inside any workflow's `labels:` prefix.
- **What the host keeps.** A workflow with no `stamp:` capability is never called. The host keeps only keys of the workflow's own `stamp:` capabilities, and never a key the spawn already has or an earlier workflow added.

### The hook never fails a spawn

- A hook that fails or panics (`catch_unwind`) is logged and adds nothing, and so does one that does not answer at once.
- A stamped label the node would refuse is dropped, not sent: a bad key, a value over 256 bytes, or a key past the 64-label limit (keys in name order). For a workflow spawn, the limit counts the workflow's own labels.

### The projects workflow

- It declares `stamp:project`. It adds `project=<name>` when the spawn has no `project` label, using `fleet_client::projects::project_for_dir`'s rules: the project with a folder holding the cwd, else the one holding the main checkout.
- Paths are compared component by component; a relative path or one with `..` is inside nothing. Folders are stored as real paths, and the cwd passed is its real path.
- **Cost.** It reads its projects first, from an in-memory list it keeps, and dropped (a generation counter) by every `new`, `edit` and `delete`, refused ones included, since only it writes its storage.
  - A spawn after the first therefore does **no** storage read, and with no projects it stops there: no `canonicalize`, no git read.
  - Otherwise it resolves the cwd (one `canonicalize`), and reads git files (`fleet_node::git::read_git`, never `git`) only when the cwd is in no project.

### When fleetd calls it

Only for the **user's** spawn of a **root** agent:
- The caller is `Caller::User` as `Node::resolve_caller` decides, which includes root shells and unknown or stale tokens.
- The labels have no `fleet.parent`.
- An agent's child (any `Spawn`, `SpawnRole` after approval or not, `git-worktree.new-agent`, worktree role, or restart by an agent) inherits its parent's labels and is never stamped.

The hook runs inside the spawn's own blocking call, so a spawn takes no extra hop; the registry is built on first use. The paths:
- `Spawn`, attached or not.
- `SpawnRole`, attached or not. The role's labels are already applied, so a role's `project` wins.
- Every workflow spawn through `NodeHost::spawn`: `git-worktree.new-agent` and worktree roles. These are stamped in the folder the agent starts in (the new worktree), so its main checkout places it. The action's own `labels` win.

### Not on a restart

**A restart keeps the agent's labels exactly as they are and is never stamped.** This deviates from issue #251, which listed "the user's restart of an unlabelled agent" as a stamping path. The overseer decided against it: a user may remove `project` on purpose to take an agent out of a project overseer's reach (0142), and a restart cannot tell that apart from an agent that was never labelled. It also leaves no unlabelled window after a restart, since nothing is set after the start. The GUI stamped the successor of a user's restart (0143, #215) until #275 removed it.

### Clients

- The clients keep stamping after the spawn (`fleet-cli`'s `stamp_spawned`, `fleet_client::projects::stamp_for`, the GUI) as the fallback for an older daemon.
- This daemon's `projects.ls` answer carries `"stamps_at_spawn": true` (`fleet_client::projects::Listing`). `fleet` and the GUI then skip their stamping altogether, so the two can never disagree.
- For older daemons, the fallback resolves the listed cwd as the hook does: its real path when it exists, else as listed, never by name.

## Consequences

- A user's agent in a project's folder starts with its `project` label, so a child it starts at once is in the project too.
- The hook, `SpawnPlace` and `stamp:` are part of the M5 workflow interface.
- `fleet-node` is unchanged. Nothing changes on the PTY path, at idle or at startup.
- **Tests:**
  - every spawn path stamps;
  - an explicit or role `project` wins;
  - agents' spawns of every kind, including after approval, are never stamped;
  - root shells and unknown tokens count as the user;
  - restarts never stamp, including one the user unlabelled;
  - a spawn at the label limit, and a worktree spawn near it, still starts;
  - an empty, missing or `..` cwd, and a bare repository's worktree;
  - a failing, panicking, pending, over-long or undeclared hook adds nothing;
  - no projects workflow gives no label;
  - the registry checks, the cache and the lazy place.
