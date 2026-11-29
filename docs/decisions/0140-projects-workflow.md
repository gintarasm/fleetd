# 0140 — Projects as a workflow

**Status:** accepted · 2026-11-29 (issue #208, Projects workstream A)

**Builds on:** [0025](0025-core-knows-agents-workflows-own-hierarchy.md) (projects as labels, workflows outside the core), [0092](0092-workflow-host-and-run-action.md) (the workflow host), [0085](0085-gui-git-branch.md) (`GitInfo`). Spec: [projects](../superpowers/specs/2026-11-29-projects-design.md) §1–§3.

## Context

A project was only the `project=` label. The user wants named projects of one or more folders that the GUI, the CLI and agents all see the same way, switchable in the GUI. The user picked a daemon workflow (spec, approach 1) over GUI-only projects and a labels-only workflow.

## Decision

- **Workflow** `projects` (`fleet-workflow/src/projects/`), built into `fleetd` next to `git-worktree`. Manifest: `storage:own` only. No spawning, no labels, no files: clients start agents in a project with the existing `Spawn` / `SpawnRole` / `git-worktree.new-agent`, passing the project's `default_folder` as `cwd`.
- **Storage:** one key per project, `project/<name>`, a JSON record `{name, folders, default_folder, aliases}`.
- **Actions:**

  | Action | Callers | Params | Answer |
  |---|---|---|---|
  | `projects.ls` | user and agents | — | `Data` ([0141](0141-action-data-outcome.md)): `{"projects":[{"name","folders","default_folder","aliases"}]}`, sorted by name |
  | `projects.new` | user | `name`, `folders` (list), `default_folder?` | `Done` |
  | `projects.edit` | user | `name`, `folders?`, `default_folder?` (empty: none), `rename_to?` | `Done` |
  | `projects.delete` | user | `name` | `Done`; never touches agents or files |

  `folders` is an `argv`-kind param, the protocol's one list kind: `fleet action run projects.new name=x -- /a /b`.
- **Names:** `[a-z0-9-]`, 1–40 characters; `all` is reserved (the GUI's All view). A name may not be another project's name or alias.
- **Folders:** absolute, `~` or `~/…`; `~` is expanded **with the daemon's `HOME`** when stored, so a client over ssh never expands it. Normalised by name (empty and `.` components dropped, no trailing `/`; `..`, relative paths, `~user`, `/` and paths over 1024 bytes refused), then, when the folder exists, **stored as its real path** (`fs::canonicalize` on the daemon's host: symlinks resolved, on macOS the case as on disk), so it matches the physical folders agents run in and a symlink cannot dodge the overlap check. 1–20 per project, no repeats. A folder equal to, inside, or holding another project's folder is refused, naming that project (component-wise: `/r` and `/rent` do not overlap; case-folded on macOS, where the filesystem usually ignores case). `default_folder` must be one of the folders; an edit that drops it must give a new one (or empty).
- **Limits:** at most 200 projects and 20 former names per project (the oldest dropped), so `projects.ls` stays far below a frame. `new`, `edit` and `delete` run one at a time (a second one while one runs fails with "try again"), so two overlapping `new`s cannot both pass the check.
- **Rename** (`edit rename_to`): the record moves to the new key and the old name joins `aliases` (a name renamed back leaves them), so agents labelled `project=<old>` still belong.
- **Membership** is not the workflow's: `fleet_client::projects::project_of` decides it from the `project` label (name or alias of a known project), else the agent's cwd inside a folder, else its repo's main checkout (`GitInfo.main_checkout`) inside a folder. Paths are compared component by component; a path with `..` (or relative, or with `~`) is inside nothing: a client never resolves it.
- **Stamping:** after a **user's** spawn from the CLI (`fleet spawn`, `fleet spawn --role`, `fleet wt new`), `fleet` sets `project=<name>` on the new agent with `SetLabels` when it has no `project` label (none given, none from its role) and the node's view places it: its cwd (its real path) or its `GitInfo.main_checkout` inside a project's folder. "The user" is the daemon's view, not an environment variable: the new agent has no `fleet.parent`, which is how the daemon records a user spawn, including one from a root shell or with a stale token (ADR 0072). An agent's child has a parent and inherits its parent's label (`child_labels`), even when its cwd is outside the project's folders. After the spawn, not before, so the folder is the one the daemon resolved (a role's own `cwd` with the daemon's `~`, a new worktree) and the role's own label is seen as applied. The agent is unlabelled for that one round trip; a failed label is a warning (it is still placed by folder). `fleet spawn --cwd` sends the folder's real path (else made absolute by name), so `..` and symlinks are resolved before the daemon and the stamp see it.
- **`GitInfo.main_checkout`** (field 5): the real path of the cwd's repository's main worktree, found as git finds it: the shared git directory's `core.worktree` (a submodule's), else the folder holding it when it is named `.git`; empty for a bare repository and for linked worktrees of a `--separate-git-dir` repository (git cannot find that main checkout from them either). A main checkout (also one with a separate git dir, and a submodule) is its own. Read from files by the node, never by running `git`; one implementation (the CLI uses the node's). A git fact, not a project one.

## Consequences

- No project concept in the core or the agent model; the protocol gains one generic outcome and one git field.
- Edits race only with other edits by the user; last write wins.
- The CLI gets `fleet project ls|new|edit|rm` and `--project` on `ls` and `tree`; the GUI builds on the same actions and `project_of` (workstream B).
