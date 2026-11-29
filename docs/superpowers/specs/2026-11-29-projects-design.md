# Projects: design

**Status:** draft for the user's approval · 2026-11-29. Decisions recorded in ADR 0140 (projects workflow), 0141 (the `Data` action outcome), 0142 (`manages = "project"`); 0143–0149 reserved.

## Intent

The user works on several things at once: fleetd itself, a rent web project, and others. Each spans one or more repos. They want to open fleetd, pick a project, and see only that project's agents, tabs and layout, then switch to another project as easily as switching tabs. The user's own words: "Project can have multiple repos associated with it … I can filter and easily switch between projects."

Today a project is only the `project=` label (ADR 0025). The sidebar groups by it, the graph draws one box per project (0073), and workspace tabs (0061) can keep projects apart by hand. There is no project you can name, open, or switch to.

## Goals

- A **project** has a name and one or more **folders** (usually repo roots).
- An agent **belongs** to a project through its `project=<name>` label, which every agent gets when it starts (from its folder, unless given), and which its descendants inherit. **Agents in one project work on that project:** a whole tree stays in its project (the user, 2026-11-29). Agents started before this feature, with no label, are placed by folder.
- **An overseer can be scoped to its project** (the user, 2026-11-29): a role with `manages = "project"` may act on every agent of its own project.
- In the GUI, **switching project** swaps the sidebar, the graph, and the tabs with their split layouts to that project's own, restored exactly as left. An **All** view shows every agent, as fleetd does today.
- Other projects' events still reach the user: a **badge** on the project picker (for example "rent-web • 1 needs you") **plus** the existing macOS notifications and toasts. Clicking a notification or toast for another project's agent switches to that project.
- The same projects in the CLI (`fleet ls --project rent-web`, `fleet project …`) and for agents, through the daemon.

## Non-goals

- No project concept in the core (node, protocol agent model). The user decided: **projects stay a workflow** (ADR 0025's direction).
- No per-project secrets, quotas or grants (M7/M7b), beyond the overseer scope above.
- No per-project roles beyond what M4b already does (project roles live in each repo's `.fleet/roles/`).
- No cross-node projects before M6: a project belongs to one daemon (one GUI target).

## Anti-goals

- Switching must not detach, kill or restart agents. Hidden projects' panes stay attached, like hidden tabs (0061).
- A "needs you" in a hidden project must never go unseen. That is why notifications stay on.
- Existing agents and setups must not need relabelling. Membership by folder sorts them.
- No new cost on the GUI's cold start or render path (0014's gates).

## Constraints

- Workflows (0090, 0092): Rust trait in `fleet-workflow`, hosted by `fleetd`, reached through `ListActions` / `RunAction`; they have key/value `storage()`, `list_agents`, `spawn`, `set_labels` within an owned label prefix, and declared capabilities. They cannot push events to clients.
- Perf: PERF_CI is currently off; the budgets still apply when it is on. Nothing new on the PTY, render or cold-start paths.
- The GUI core stays toolkit-free (0029).

## Approaches

Three ways were considered (in the conversation, 2026-11-29):

1. **A projects workflow in the daemon** — owns the project list in workflow storage, offers actions; membership by cwd against each project's folders, `project` label as override; the GUI keeps each project's tabs and layouts in its saved state. One source of truth for GUI, CLI and agents; works over ssh. Most work.
2. **GUI-only projects** — projects in the GUI config, membership computed by the GUI. Fastest, but not a workflow, invisible to the CLI and agents, per machine.
3. **A labels-only workflow** — only stamps `project=` on agents it starts. Smallest, but agents started any other way fall out of their project; multiple repos become bookkeeping.

**The user picked 1.**

## Design

### 1. The `projects` workflow (daemon)

- New built-in workflow `projects` in `crates/fleet-workflow/src/projects/`, registered next to `git-worktree`.
- **Storage:** one key per project, `project/<name>`, value a small JSON (or TOML) record:

  ```toml
  name    = "rent-web"
  folders = ["~/Developer/rent-web", "~/Developer/rent-web-api"]
  # optional
  default_folder = "~/Developer/rent-web"   # where New agent starts; else folders[0]
  ```

  *Overseer's call:* workflow storage, not files under `~/.fleet/projects/`. The workflow host has storage but no file writes, and projects are edited through the GUI and CLI. (If the user wants hand-editable files, the host would need a write primitive; see Open questions.)
- **Names:** lowercase, `[a-z0-9-]`, 1–40 characters; `all` is reserved.
- **Aliases** (*overseer's call*): `projects.edit rename_to` keeps the old name in an `aliases` list, so agents labelled `project=<old>` (labels the workflow can't rewrite, and inherited ones can't change) still belong. The GUI moves its saved tabs for the old name to the new one.
- **Folders:** given as absolute or `~/…`, stored **absolute** (`~` expanded on the daemon's host at `new`/`edit` time, so a client over ssh never expands `~` itself), normalised (no `..`, trailing `/` removed), 1–20 per project. Two projects may not list the same folder or one inside another's (so membership is unambiguous); `projects.new` / `projects.edit` refuse overlaps with the conflicting project named.
- **Actions** (all through `RunAction`, so the CLI's `fleet action run` and the GUI's Run Action… get them for free):

  | Action | Who | Params | Does |
  |---|---|---|---|
  | `projects.ls` | anyone | — | lists projects (name, folders, default_folder) |
  | `projects.new` | user | name, folders, default_folder? | creates |
  | `projects.edit` | user | name, folders?, default_folder?, rename_to? | changes |
  | `projects.delete` | user | name | deletes the record (never touches agents or files) |

  Agents may call `projects.ls`; create/edit/delete are user-only, like git-worktree's prune.

- **No `projects.new-agent`** (*overseer's call*, from the builder check): the workflow host can only `spawn(SpawnAgent)`, not spawn a role, and roles already route their worktree case through git-worktree. Clients start agents in a project with the existing `Spawn` / `SpawnRole` / `git-worktree.new-agent`, passing `cwd = default_folder` (or another project folder). That keeps this a small workflow with no `Host` trait change.
- **Structured results** (*overseer's call*, own ADR 0141): today an `ActionResult` is `ActionDone{message}`, `Spawned`, `View` (diff/table/text) or `Refused`, so clients can't read `projects.ls` as data. Add one generic outcome, `Data { json }` (a JSON document with a workflow-defined schema), usable by any workflow; `projects.ls` returns `{"projects":[{"name","folders","default_folder","aliases"}]}`. The CLI renders it as a table; the GUI parses it. This is the one protocol change, and it adds no project concept to the protocol.

### 2. Membership

The user decided (2026-11-29): **the project goes with the label, and the label goes down the tree.** `child_labels` already makes a child inherit its parent's labels, `project` included, and refuses a different value; that is now the rule, not a problem.

**Stamping at spawn.** When the user starts an agent (GUI, CLI) without a `project` label, the client computes the project from the cwd (rules 2–3 below) and adds `project=<name>`. A role's own `project=` label (M4b) wins over the computed one. Agents' children inherit, as today. An agent's child whose cwd is outside the project's folders **stays in its parent's project: allowed, not refused** (the user, 2026-11-29).

One pure function, shared by everyone: `fleet_client::projects::project_of(agent, &projects) -> Option<&str>`:

1. The agent's `project=<name>` label, if `<name>` (or an alias) is a known project.
2. Else (agents without the label, e.g. started before this feature or by an old client): the project whose folder contains the agent's cwd, compared component by component after normalising (`~/dev/rent` must not match `~/dev/rent-web`).
3. Else, the project whose folder contains the **main checkout** of the cwd's git repo, so worktrees (`fleet wt`, plain `git worktree add`, `../fleetd-wt/…`) belong to their repo's project. *Overseer's call:* `GitInfo` (ADR 0085, already computed per agent by the node) gains `main_checkout`, the absolute path of the main worktree (from `git rev-parse --git-common-dir`). A git field, not a project concept.
4. Else none: the agent shows only in **All**.

A `project` label naming no known project gives no project, and the sidebar keeps grouping by the label as today.

**Graph and sidebar tree:** a tree is in one project, so a project view shows whole trees, as 0073 draws them. In All, the graph's project boxes use `project_of`, falling back to 0073's rule (label, git root, cwd).

### 2b. Overseer scope per project (ADR 0142)

- A role may set `manages = "project"` (next to M4b's `"descendants"` and `"fleet"`). Its agent's reach is every agent whose `project` label has the **same value as its own**, excluding itself and the user's root shells, exactly as `"fleet"` excludes them (ADR 0134). An agent with `manages = "project"` and no `project` label reaches only its descendants.
- The core compares one label value and never learns what a project is, so projects stay a workflow. It extends `fleet_node::scope::Reach` with `Project(String)` (the label value, read once at the handshake from the caller's labels and role snapshot, re-read when labels change, as `Fleet` is since #202).
- Rules carried over from `"fleet"` (0130 §4, 0131, #204's fixes): only a **user** role may grant it, its `spawnable_by` must not include `"any"` (overseer's call: `["user"]` or a list of user-side roles), only a root agent gets it (no `fleet.parent`), it never permits `SetLabels` or acting on the user, and spawning stays descendant-scoped. `manages = "fleet"` stays for a global overseer.
- Since the label is inherited and can't be changed, an overseer's children are always in its project, and a project overseer can't move agents across projects.

### 3. CLI

- `fleet project ls`, `fleet project new <name> <folder>…`, `fleet project edit …`, `fleet project rm <name>`: thin wrappers over the actions.
- `fleet ls --project <name>` and `fleet tree --project <name>`: filter with `project_of` (fetches `projects.ls` once per command).

### 4. GUI

- **Picker** in the titlebar, left of the tab strip: the current project's name (or "All") with a ▾ menu listing All + projects, each with its badge. Palette: "Switch to project <name>", "New project…", "Edit project…". Key: ⌘⌥P opens the picker (*overseer's call*; free today); ⌘⌥0 = All is optional.
- **Per-project workspace:** a new `GuiState` field `project_tabs`, keyed by target and project, holds each project's saved tabs. The existing `tabs` (and `layouts`) fields keep meaning the All view, so older builds still read them and an existing user's tabs become their All view with nothing lost. Switching shows that project's saved tabs; a project never opened starts with one empty pane.
- **Hidden projects stay attached** (as hidden tabs, 0061): switching is instant. Pane ids stay unique across all tabs of all projects.
- **Sidebar and graph** show only the current project's agents (All: everything). The sidebar's existing grouping applies inside a project as it is (Group by Folder groups by the `project` label, then cwd; Group by Repository gives one group per repo).
- **New agent / New terminal** in a project default to its `default_folder` (sent as the `cwd` of the existing `Spawn`/`SpawnRole`), and the sheet's folder picker offers the project's folders first.
- **Badge:** per project, counts of agents needing you (0042's waiting status) and, secondarily, newly ended agents since last viewed; shown in the picker and its menu.
- **Notifications:** unchanged triggers; each carries the agent's project; clicking a notification or toast switches to that project, then focuses the agent as today.
- **Projects list refresh:** the GUI fetches `projects.ls` on connect (lazily, after first paint, not on the cold-start path), after its own edits, and when the picker menu opens. Membership is recomputed only when the agent list or the project list changes, never per frame.
- **Settings › Projects:** list with New / Edit / Delete (forms over the actions).

### 5. Docs

README section, the fleet skill (agents: `projects.ls`, `fleet ls --project`, what `manages = "project"` means), `docs/plan.md` milestone row.

## Tests

- Workflow: name/folder validation, `~` stored absolute, overlap refusal, rename keeps an alias, user-only actions refused for agents, `projects.ls` returns `Data`.
- `project_of`: label, alias, unknown label, cwd prefix (component-wise), worktree via `main_checkout`, none.
- Stamping: GUI and CLI spawns get `project=` from the cwd; a role's `project=` wins; an agent's child inherits it even with a cwd outside the project.
- Scope: `manages = "project"` reaches same-label agents only, never root shells or other projects; refused in project roles and for agent-started roles; label change re-reads the reach.
- Node: `GitInfo.main_checkout` for a main checkout, a linked worktree, and a non-repo cwd.
- GUI core: per-project tabs saved and restored, old `tabs` data becomes All, badge counts, notification click switches project, membership recomputed only on list changes.
- CLI: `fleet project …` and `--project` filters.

## Performance

No new hot path. Membership is computed on list change (O(agents × folders), small). One extra request after connect. No new benchmark; existing GUI cold-start and render gates must not move.

## Workstreams (proposal)

| Wave | Workstream | Files |
|---|---|---|
| 1 | **A. Workflow + membership + CLI**: `fleet-workflow/src/projects/`, the `Data` action outcome (ADR 0141), `GitInfo.main_checkout`, `fleet-client::projects`, stamping in `fleet-cli` spawn, `fleet project …` | daemon/node/client only |
| 1 | **S. Project scope**: `manages = "project"` in the role loader and `Reach::Project` in the scope checks (ADR 0142) | fleet-node roles + scope, fleetd scope |
| 2 | **B. GUI**: picker, per-project tabs, sidebar/graph filter, badge, notification switch, Settings › Projects | `fleet-gui` only |
| 3 | **C. Docs**: README, skill, plan | docs |

A and S are independent (S needs only the `project` label). B depends on A's `project_of` and the `Data` shape, and stamps labels at GUI spawns.

## Left to the builders

Exact storage encoding, action param names beyond the table, picker styling, badge layout.

## Open questions for the user

None left: the user answered membership, overseer scope, and cwd outside the project (allowed) on 2026-11-29. The remaining calls are marked *overseer's call* above.
