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
- **Folders:** absolute, `~` or `~/…`; `~` is expanded **with the daemon's `HOME`** when stored, so a client over ssh never expands it. Normalised (empty and `.` components dropped, no trailing `/`); `..`, relative paths, `~user` and `/` are refused. 1–20 per project, no repeats. A folder equal to, inside, or holding another project's folder is refused, naming that project (component-wise: `/r` and `/rent` do not overlap). `default_folder` must be one of the folders; an edit that drops it must give a new one (or empty).
- **Rename** (`edit rename_to`): the record moves to the new key and the old name joins `aliases` (a name renamed back leaves them), so agents labelled `project=<old>` still belong.
- **Membership** is not the workflow's: `fleet_client::projects::project_of` decides it from the `project` label (name or alias of a known project), else the agent's cwd inside a folder, else its repo's main checkout (`GitInfo.main_checkout`) inside a folder.
- **Stamping:** user spawns from the CLI (`fleet spawn`, with or without `--role`) that give no `project` label and whose role sets none get `project=<project_for_dir(cwd)>`. Agents' children inherit their parent's label (`child_labels`), even when their cwd is outside the project's folders.
- **`GitInfo.main_checkout`** (field 5): the absolute path of the cwd's repo's main worktree (`git rev-parse --git-common-dir`'s parent), empty outside a repo or for a bare repo. A git fact, not a project one.

## Consequences

- No project concept in the core or the agent model; the protocol gains one generic outcome and one git field.
- Edits race only with other edits by the user; last write wins.
- The CLI gets `fleet project ls|new|edit|rm` and `--project` on `ls` and `tree`; the GUI builds on the same actions and `project_of` (workstream B).
