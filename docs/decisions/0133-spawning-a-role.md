# 0133 — Spawning a role (M4b workstream B)

**Status:** accepted · 2026-11-29 (issue #198)

**Implements:** [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md) §3, §4's `fleet spawn --role` and `fleet role show --agent`, and §5's `spawnable_by`, under [0130](0130-roles-v1.md) and [0131](0131-m4b-roles.md), including the user's answers 1, 4, 5 and 8. It builds on [0132](0132-role-files-and-loader.md) (the loader, A) and [0134](0134-m4b-fleet-scope.md) (the reach, C). It does not re-decide them. This ADR records what the builder chose where the spec left a choice, and the program checks the spec asked for.

## Decision

### Where the pieces are

- **`fleet_node::roles::build`** (pure) turns a resolved role and the request (`Ask`: vars, cwd, `from_dir`, name, labels, prompt) into the program, args, cwd, env and labels, plus a **`RoleStamp`** (role name, source, `manages`, `RoleSnapshot`). `rebuild` does the restart side and `changed_since` the `ShowRole { agent_id }` side.
- **`Node`** has `spawn_role_by`, `spawn_role_attached_by` and `spawn_role_for_workflow`. Each is the plain spawn path with the stamp: narrowing as for any spawn, then `fleet.role`, then the row. It also has `precheck_role_spawn`, `may_spawn_role` (the caller's role read from its own row), `role_of`, `role_snapshot`, and `reach`, which reads `agent_roles.manages`. C's test setter is kept and wins over the row.
- **`fleetd/src/server/role.rs`** has the `SpawnRole` handler, the approval round trip, the worktree path and `ShowRole { agent_id }`. **`fleet-cli/src/role.rs`** has `spawn --role` and `role show --agent`.

### Store (schema 14)

- `agent_roles` is as the spec has it. `Store::insert_agent_with_role` writes the agent row, its scrollback path and the role row in **one transaction**, so a failed insert leaves neither behind. A spawn that fails after the insert deletes the agent row, and the role row goes with it by cascade.
- `replace_agent` copies the old row to the successor **unless the successor already has one**, in the same transaction. A role agent's restart always stores a fresh row, so the copy only matters for a successor that has none.

### Spawning (spec §3)

- **Lookup dir:** `SpawnRole.cwd` if given, else `from_dir`. A relative one reads no project roles.
- **Errors:**
  - A load error is refused as `role <name>: <error>`. `unknown role` keeps A's wording.
  - A caller that `spawnable_by` does not allow gets `forbidden: role x is spawnable only by …` (A's `may_spawn` text). An agent counts with the role in its **own row**, never with its label.
- **cwd:** an explicit cwd and `from_dir` must be absolute. The role's `~` is expanded with the agents' `HOME` (the login env, as for built-in detection). A project role's relative `cwd` is joined to its checkout, which is found from the role file's path. If neither the request nor the role gives a folder, the spawn is refused with `role x names no folder: give a cwd to start it in`. It does not fall back to the daemon's folder.
- **Name:**
  - `SpawnRole.name` is checked with 0052's `check_name`.
  - Else the role's pattern is used, `{n}` counted against the running agents' names, and the result is checked.
  - Else 0052's `default_name`, over the role's own program arguments and the **prompt**. The instructions are left out, so the task word comes from the task, as the spec intends. The spec said "the built argv", which contains the instructions.
  - A `name` key in `SpawnRole.labels` is refused (`give the agent's name as its name, not as a label`).
- **Labels:** the role's labels, then the request's on top, then `name`. Narrowing then runs unchanged. A role label that conflicts with an inherited one is refused by the existing `child_labels` check, which names the key. `fleet.role` is inserted **after** narrowing, so neither a role, a request nor a parent can set it. `PendingSpawn.labels` shows it too.
- **Arguments:**
  - **A task prompt that starts with `-`** must never be read as an option (`--dangerously-skip-permissions`). For claude, codex and omp it goes after `--`. All three were checked with the installed versions: claude 2.1.332 took `-p -- --version` as a prompt; codex 0.172.0 and omp 19.3.0 put the word after `--` in the first user message. claude also takes an option value that starts with `-` as the value. For any other program, where the instructions and the prompt are one positional, a leading `-` is refused.
  - **The built argv is capped at 256 KiB** after var substitution (`roles::MAX_ARGV_BYTES`). Up to 16 vars of 1 KiB each, substituted many times over, could otherwise exceed `ARG_MAX` or the approval card's frame.
- **`SetLabels` on a role agent** checks only the keys being set or removed, plus the count after the merge. The stored `fleet.*` keys (`fleet.role`, `fleet.parent`) are the core's and are not re-checked, so renaming and relabelling a role agent works (the GUI's Rename and Edit Labels, `fleet rename`, `NodeHost::set_labels`).
- **Admission:** `SpawnRole` admits itself instead of in `handle`, as `RunAction` does. A plain role spawn takes the admission around the spawn itself. A worktree spawn's host calls are admitted one by one, so a long `git worktree add` never holds off a daemon restart.
- **fleetd and fleet-client:** `fleetd` now has `fleet-client` as a normal dependency (spec §3 step 5, for `names::live_names`). It adds no crate to the binary. `prost` moves from fleet-node's dev-dependencies to its dependencies, to encode the snapshot. It is already linked through `fleet-proto`.

### Approval (spec §3 step 7)

- For an agent caller with `spawn_approval`, the role is resolved and built **before** asking, so the card shows the real command and `PendingSpawn.role`.
- The approval task hands the request back to the loop **together with the build it was asked with** (`approval::Approved`). Nothing is held per connection, so a denied request leaves nothing behind.
- After approval the role is resolved and built again. It must match the earlier build on program, args, cwd, env, every label except `name`, the source, `manages` and `worktree`, or the spawn is refused with `the role changed while waiting for approval`. This check comes first, so a role that became `worktree = true` while waiting is refused, not asked about a second time inside the workflow. `name` is left out because `{n}` may have moved on while the spawn waited, and that is not a change to the role.

### Worktree roles

- With `worktree = true` or `SpawnRole.new_worktree`, the built spawn goes to `git-worktree.new-agent` with these params:
  - `slug` and `name`: the agent's name;
  - `repo`: the resolved cwd;
  - `command`: the built argv;
  - `labels`: the rest of its labels;
  - `base` and `branch`: from the request.
- The workflow does not change. `NodeHost` gains an optional `RoleSpawn` (stamp and env). Its `spawn` adds the role's env, puts the role on the approval card, and calls the `spawn_role_*` variant. Approval therefore happens once, inside the host, and a refusal rolls the worktree back as for any action.
- **Folder:** the agent starts in the same folder inside the new worktree as the resolved cwd is under its checkout (a project role's `cwd = "crates/x"` starts in `<worktree>/crates/x`), when that folder exists there. Otherwise it starts at the worktree's root.
- **Reply:** `spawned`. With `attach`, the action's task hands the agent back to the connection's loop, which attaches to it and answers `spawned_attached`. Output from before the attach arrives as the screen snapshot. If the attach fails (the agent already exited), the answer is `spawned`.
- The workflow's spawn takes no `priority`, so `SpawnRole.priority` has no effect on a worktree spawn.

### Restart (spec §3, answer 8)

- An agent with a row has its role **resolved again by name**, with its cwd as the lookup dir. The role files are read **before** the spawn gate is taken.
- **Found and loading, with the snapshot's vars fitting:**
  - program, args and env come from the current definition, with the snapshot's vars and prompt;
  - labels stay the agent's, plus the role's current labels for keys the agent lacks;
  - a new snapshot is stored. It is the snapshot with the role and the instructions taken from the current definition and a new `spawned_unix_ms`.
- **Not found, a load error, or vars that do not fit:** the agent restarts **as it was**: its old program and args, with the snapshot's env re-applied, and the old snapshot is stored again. `Restarted.note` gives the reason, for example `role "coder" not found; restarted from its snapshot`. The CLI prints the note to stderr. Vars that do not fit means a var the current role needs that the snapshot lacks (answer 8), or a var the snapshot has that the role no longer declares. The second case is the builder's call: both mean the snapshot's vars no longer fit the definition, and in both the snapshot is what was started (and approved).
- **A restart never changes the role's side or widens its reach.** If the name now resolves to the other side (a user role written where a project role was, or a user role deleted with a project role of that name left), or the role now says `manages = "fleet"` where the agent was started with descendants, the restart falls back to the snapshot and the note says why. Without this, a child an agent started from a repository's `overseer` would come back managing the fleet once the user wrote their own `overseer`, with that agent as its parent.
- **A snapshot fallback keeps `manages = "fleet"` only while the role grants it.** If the role still exists but no longer grants it (it was edited to descendants, or it is broken), the agent restarts with descendants: the stored `manages` and the snapshot's are both changed. The note ends with `without manages = "fleet", which the role no longer grants`. A deleted role keeps its snapshot as it was, per answer 8.
- **Only a root agent reaches the fleet.** `Node::reach` answers `Fleet` only for an agent with no `fleet.parent`, whatever its row says. `spawn_role_*` also refuses a role that manages the fleet when an agent spawns it. `spawnable_by = ["user"]` already prevents this, so these two checks hold even if an earlier one fails.
- **`spawnable_by` is checked against the restarter,** with the definition the restart uses: the current one, or the snapshot's (an empty list in a snapshot is read as user-only, failing closed). The user cannot restart a role that does not list `"user"`, the same rule as for a spawn.

### `ShowRole { agent_id }`

- The reply has the snapshot, plus the role as it resolves now from the agent's cwd, with its instructions.
- `changed_since` is set when the role is gone, fails to load, has a different `RoleInfo`, or substitutes to different instructions.
- An agent without a row gets `agent N has no role` (CLI exit 2).

### Program flags (open question 1): checked with installed binaries

Both programs were installed with npm into a scratch prefix (no sudo). They are not on this Mac's `PATH`.

- **claude** (Claude Code 2.1.332): `--append-system-prompt <text>`, as the spec says.
- **codex** (`codex-cli 0.172.0`, npm `@openai/codex`):
  - **Test:** a role whose `program` is a `codex` wrapper script was spawned through a real fleetd. The script ran `codex debug prompt-input` on the argv fleetd built. The instructions contained double quotes, single quotes, a backslash, `'''` and newlines, and the `toml` crate encoded them as a multi-line basic string (`"""…"""`).
  - **Result:** codex's own developer message ("You are Codex, …") is **kept**. The instructions arrive **byte for byte** as a separate developer message after it, and the task prompt is the user message. `developer_instructions` is therefore added to the base instructions, not swapped for them.
- **omp** (`omp/19.3.0`, npm `@oh-my-pi/pi-coding-agent`):
  - **How it ran:** with bun 1.4.5 from npm. The machine's bun 1.3.5 is older than the package's `bun >= 1.4.4`. omp's own `parseArgs` and `resolvePromptInput` were run on fleetd's argv.
  - **Arguments:** `--append-system-prompt` takes the next token as is, even when it starts with `-`, and the next positional becomes the first message.
  - **Found a problem:** `resolvePromptInput` reads a **one-line** value as a file path when that file exists. `/etc/hosts` gave the hosts file. A value that contains a newline is always the text itself.
  - **Fix:** fleetd adds a trailing `\n` to omp instructions that have none (`roles::build_argv`). The flag table is otherwise as the spec has it.
  - **Not checked:** omp's help says the flag "Appends text or file contents to the system prompt", which is append, not replace. That is the help text only, because a full omp run needs a model account.

## Consequences

- With roles stored, every check of C's follows from `Node::reach`. An overseer spawned with `fleet spawn --role overseer` reaches the fleet, and a coder it spawns has the M3 reach.
- Built-in and preset spawns through `SpawnRole` get `fleet.role` (answer 5). A preset's slug is the role name. A plain `Spawn` sets no role.
- Workstream D reads `RoleSnapshot` through `ShowRole { agent_id }` and `Restarted.note`. The proto is A's, unchanged.
- **CLI:** `Restarted.note` and the errors of `spawn --role` and `role show` are escaped as wave 1's `cell()` escapes, because they carry names and text a repository controls.
- Tests:
  - `roles::build`: argv for claude, codex (the TOML value round-trips through `toml`), omp (the newline) and other programs; a prompt that starts with `-` (`--`, or refused); the argv cap; vars, cwd, names, labels; the stamp from its snapshot; rebuild, `changed_since`, the side and `manages` rules, and the fallback's `manages`.
  - `store`: the one transaction, a failed insert, cascade and the restart copy, and the 13 → 14 migration with a schema comparison and the cascade on the migrated table.
  - `fleet-node/tests/role_agents.rs`: `fleet.role` and the row, reach, a failed spawn, `fleet.role` refused in `Spawn` and `SetLabels`, a narrowing conflict, `spawnable_by` by role and source, and restart from the current definition and from the snapshot (deleted, broken, new var) with its `spawnable_by` (the snapshot's when the role is gone). Also: a user role that appears under a project role's name, a deleted user role with a project role of that name, the fallback dropping `manages = "fleet"`, an agent refused a fleet role, and rename and label on a role agent, both a root and a child.
  - `fleetd` `server::role`: spawn with vars, pattern and `{n}`; `show --agent` and `changed_since`; unknown role, missing var and broken role; agents' `spawnable_by`; approval with re-resolution (the command changed, or only `worktree`); attach; the restart note; a preset; worktree spawns, attached and not, in a project role's relative folder, restarted in their worktree, and rollback on a denied approval.
  - `scope`: no agent sets or removes `fleet.role`.
  - `fleet-cli/tests/role.rs`: `spawn --role` and `role show --agent` end to end, the restart note, and exit codes 1, 2 and 3.
- Perf not measured (`PERF_CI` off). Nothing runs at idle or at startup.
  - A role spawn reads role files on the blocking pool.
  - The agents' reach is one indexed `agent_roles` read where `Node::reach` was a constant.
  - A restart of a role agent re-reads its role. A restart of any other agent does one indexed read.
