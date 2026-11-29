# M4b "Roles": design

**Date:** 2026-11-29 · **Status:** proposed (for the user's review before agents start)

**Sources:** [0130](../../decisions/0130-roles-v1.md) (roles v1, the accepted decision this spec implements), [0035](../../decisions/0035-agent-roles.md) (agent roles, phased), [0084](../../decisions/0084-gui-command-presets.md) (presets, superseded by roles), [0072](../../decisions/0072-agent-identity-by-session.md) (caller identity), [0033](../../decisions/0033-satellite-milestone.md) / [0034](../../decisions/0034-agent-communication.md) (agents spawn agents, descendant scope, mailbox), [0079](../../decisions/0079-spawn-approval.md) (spawn approval), [0052](../../decisions/0052-agent-names.md) (names), [0090](../../decisions/0090-m4-workflows.md) and [the M4 spec](2026-11-23-m4-workflows-design.md) (`ReadFile`, git-worktree, the workflow host), and [0131](../../decisions/0131-m4b-roles.md) (this PR). This spec does not re-open 0130. It fills in what 0130 left to the milestone, answers the three items 0130 left open (as proposals, see the last section), and splits the work for parallel agents.

## Intent

The user writes an **overseer** once, in `~/.fleet/roles/overseer.toml`, and starts it with `fleet spawn --role overseer` or one click in the GUI. Only the user can start it, and it can see and manage every agent on the daemon. Workers are roles too (`coder`, `reviewer`). The user writes them, or the repository ships them in `.fleet/roles/`, and the overseer starts them with `fleet spawn --role coder --var issue=212 "…"`. Every client gets the same definition because the daemon resolves it. An agent keeps the role it was started with in the `fleet.role` label, and nobody can change that label. Restart and Duplicate pick up the latest edit of the role file. The GUI's presets become roles, so there is one list of "things you can start" instead of two.

## Goals

1. **Role files** in `~/.fleet/roles/` (user) and `<checkout>/.fleet/roles/` (project), loaded and checked by the daemon. A bad file shows its load error instead of disappearing. Presets and the built-in program defaults are roles too.
2. **Spawning a role** from the CLI, from agents and from the GUI, with `--var`. The instructions are passed in the way each program takes them. The `fleet.role` label is set, and the definition is snapshotted for later restarts.
3. **Scoping:** `spawnable_by` is checked at every spawn and restart. `manages = "fleet"` widens an agent's M3 scope to every agent on the daemon, and only in user roles that only the user may start.
4. **Seeing roles:** `fleet role list` / `fleet role show`, and Settings › Roles.
5. **Making a role without an editor:** Save as role… in the GUI.

## Non-goals

- **The role editor** (New, Duplicate and Delete in Settings, project-scoped saves, `DeleteRole`): M4c (0130 §5).
- **Supervision** (restart policy, rotation, heartbeat, 0035 §3): M5b. **Grants, command scopes, `may_spawn`, tool rules and queues** (0035 §2 and §4): M7b.
- **Inheritance** (`extends`), templating beyond `{var}`, and secrets in `env` (0130 §1).
- **Remote nodes** (M6): the daemon reads role files from its own disk. Reading a project's roles from another node through `ReadFile` arrives with the controller (see "Where roles are read" and open question 2).
- **File watchers**: roles are read when they are asked for, never in the background.

## Constraints

- **Protocol:** additive only, and `PROTOCOL_VERSION` stays 2. New request kinds go in the block reserved below (115–124). `main` uses `Request`/`Response` field numbers up to 96, and M4 reserved 97–114. An old client skips the new fields. A new client talking to an M4 daemon gets "empty request" for `ListRoles` and falls back (GUI: its local `[[gui.presets]]` and `PATH` detection, as today; CLI: an error that names the old daemon).
- **Store:** `SCHEMA_VERSION` is 13 on `main` (M4's `workflow_kv`). M4b takes **14** (`agent_roles`, workstream B).
- **Security:** 0072's limit stands. The rules hold against an agent that forgets or drops its token, not against a determined same-uid process. An agent can write `~/.fleet/roles/` with its own shell. 0130 accepts that ("agents are not meant to edit these"), and the skill says not to.
- **Perf (0014):** nothing new runs at idle or at startup. That means no watchers, no role loading when the daemon starts, and no role loading when the GUI launches (`gui_cold_start_ns`). Role files are read on a blocking thread when a request needs them. While `PERF_CI=off`, agents run tests, clippy and fmt only and write "perf not measured (PERF_CI off)". They never touch baselines, `docs/perf-log.md` or `Perf-Approved`.
- **The core still has no git knowledge** (0025). The project's checkout is found by looking for a `.git` entry, the same file read `fleet_node::git` (0085) already does. A role with `worktree = true` goes through the git-worktree workflow.
- **`fleet-gui/src/core` stays gpui-free:** the role list model, the sheet's role and variable fields, and Save as role's file model live there.

## Design

### 1. Role files and loading (workstream A, ADR 0132)

A new module, **`fleet_node::roles`**, holds the loader, the checks, resolution, variable substitution and the per-program instruction table. All of it is pure functions over a small `RoleFs` trait (read file, list dir) with a real and a fake implementation, so the tests need no daemon. `fleetd` calls it on blocking threads.

**Where roles are read:**

| Source | Location | Who may edit |
|---|---|---|
| User | `<state_dir>/roles/*.toml` (`~/.fleet/roles/`). The daemon uses its own `--state-dir`, so test daemons stay isolated | the user (agents are not meant to) |
| Preset | `[[gui.presets]]` in `<state_dir>/config.toml` (0130 §2) | the user |
| Built-in | the program defaults found on the daemon's login-shell `PATH` (0024) plus 0084's extra folders: `claude`, `claude-continue`, `codex`, `omp` | nobody |
| Project | `<checkout>/.fleet/roles/*.toml`. `<checkout>` is the nearest directory at or above the lookup dir that has a `.git` entry (directory or file). A linked worktree therefore reads its own branch's copy | the repository (agents too) |

- **Lookup dir:** the spawn's explicit `cwd` if given, else the client's `from_dir` (the CLI's shell cwd, the GUI sheet's folder). It is never the role's own `cwd`, because resolution has to finish before that field can be read.
- **Precedence on a name clash:** user file > preset > built-in > project. A project role can therefore never shadow a role from the user's side. That is 0130 §4 ("cannot shadow a user role"), extended to presets and built-ins so that a repository cannot add instructions to the plain "Claude" button. A shadowed entry is still listed, as `shadowed by <source>`.
- **Built-ins and presets:** as in 0084, a `presets` key in `[gui]` turns the built-ins off (`presets = []` means no built-ins and no presets). Built-in detection is a few `stat`s per `ListRoles`, with no cache. That is microseconds, and it picks up a program installed after the daemon started.
- **Remote targets:** the daemon reads **its own** roles and config. A GUI connected over ssh now lists the remote host's roles and presets, not the Mac's. This changes 0084 for remote targets (open question 6).

**File format:** 0130 §1's fields, read with the `toml` crate (`fleetd` already depends on it). For field order and comments, see 0130.

**Checks** (each failure is a **load error**: the role is listed with the error and cannot be spawned):

- **Name** (the file stem): `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`. `user` and `any` are reserved because `spawnable_by` uses them. A preset's name, such as "Claude (continue)", becomes a slug (lowercase, runs of other characters → `-`, so `claude-continue`), and the original name is kept as its display **title**. Built-ins have fixed slugs and titles. File roles' title is their name.
- **Unknown keys** are an error, not a warning. A key from a newer fleetd (M5b's `supervise`, M7b's `grants`) may restrict the role, so ignoring it would fail open.
- `program`: a non-empty array of non-empty strings.
- `instructions` (a file) and `instructions_text` (inline) are mutually exclusive. `instructions` is relative to the role file's folder, with no absolute path and no `..`. It is read when the role is loaded (so a missing file is a load error) and again at spawn. Instructions are at most **64 KiB** of UTF-8, which keeps one argv entry well under `ARG_MAX`.
- `vars`: names `[a-z_][a-z0-9_]{0,31}`, unique, at most 16. `n` is reserved (below).
- `name` (the agent-name pattern): after substitution it must pass 0052's name check. Placeholders are the declared vars plus `{n}`.
- `labels`: 0025's label limits. No `fleet.*` keys, and no `name` (the pattern sets that).
- `env`: keys `[A-Za-z_][A-Za-z0-9_]*`, and no `FLEET_*` (fleetd's own: `FLEET_AGENT_TOKEN`, `FLEET_AGENT_ID`, …). At most 64 entries, and values at most 4 KiB.
- `cwd`: absolute or `~/…` in a user role. In a project role it may also be relative to the checkout root (`cwd = "crates/fleet-gui"`). It need not exist at load time; a spawn into a missing folder fails as today.
- `description`: at most 200 characters.
- `spawnable_by`: `"any"`, or a non-empty list of `"user"` and role names (names are not resolved at load: a role named there may not exist yet).
- `manages`: `"descendants"` or `"fleet"`. `"fleet"` loads only in a **user** role whose `spawnable_by` is exactly `["user"]`. Otherwise the error is `manages = "fleet" needs a user role with spawnable_by = ["user"]` (0130 §4). A project role with `manages = "fleet"` fails to load with `project roles cannot set manages = "fleet"`.

**Variables:** `{var}` is replaced only for **declared** vars, in `instructions` / `instructions_text` and `name`. Any other `{…}`, such as a Rust snippet's `{}` or `{x}`, stays literal, so instructions need no escaping. At spawn every declared var must be given, and a given var the role does not declare is an error (0130 §1). Values are at most 1 KiB, with no control characters except `\n` and `\t`. **`{n}`** in `name` is not a var. The daemon gives it the smallest integer ≥ 1 that makes the name unique among live agents (`reviewer-{n}` → `reviewer-1`, `reviewer-2`).

**Errors are per file:** one broken file never hides the others. A file over 256 KiB, or a roles dir with more than 500 entries, is reported once and skipped.

### 2. Protocol (workstream A owns all M4b proto)

Field numbers in `Request.kind` / `Response.kind`: block **115–124**.

| Request | No. | Reply | Who |
|---|---|---|---|
| `ListRoles { from_dir }` | 115 | `RoleList role_list = 115` | user, agents |
| `ShowRole { name, from_dir }` or `{ agent_id }` (oneof) | 116 | `RoleDetail role_detail = 116` | user, agents (`agent_id` must be in the caller's reach, §5) |
| `SaveRole { RoleSpec spec, string instructions, bool replace }` | 117 | `Ack` | user only |
| `SpawnRole { … }` | 118 | `spawned = 2`, or `spawned_attached = 8` with `attach` | user, agents |
| *(`DeleteRole`, M4c)* | 119 | | |
| *spare* | 120–124 | | |

```proto
enum RoleSource { ROLE_SOURCE_UNSPECIFIED = 0; ROLE_USER = 1; ROLE_PROJECT = 2; ROLE_BUILTIN = 3; ROLE_PRESET = 4; }
enum RoleManages { ROLE_MANAGES_DESCENDANTS = 0; ROLE_MANAGES_FLEET = 1; }

message RoleSpec {                 // a role as written (0130 §1), never resolved
  string name = 1;
  string title = 2;                // display name (presets, built-ins); = name for files
  string description = 3;
  repeated string program = 4;
  string instructions_file = 5;    // as written, relative
  bool has_instructions = 6;       // either form is set
  string cwd = 7;
  bool worktree = 8;
  map<string, string> labels = 9;
  map<string, string> env = 10;
  string name_pattern = 11;
  repeated string vars = 12;
  repeated string spawnable_by = 13; // ["any"] when "any"
  RoleManages manages = 14;
}
message RoleInfo {
  RoleSpec spec = 1;               // partial when `error` is set
  RoleSource source = 2;
  string path = 3;                 // the file; empty for built-ins and presets
  string error = 4;                // a load error: not spawnable
  RoleSource shadowed_by = 5;      // set when a higher source has the name
}
message RoleList { repeated RoleInfo roles = 1; string checkout = 2; /* the project root used, or empty */ bool presets_in_use = 3; }
message RoleDetail {
  RoleInfo role = 1;               // by name: the current definition
  string instructions = 2;         // the text, unsubstituted
  RoleSnapshot snapshot = 3;       // by agent: what it was spawned with
  bool changed_since = 4;          // by agent: the current definition differs from the snapshot
}
message RoleSnapshot {             // stored per agent (§3), also the reply above
  RoleInfo role = 1;
  string instructions = 2;         // substituted, as passed
  map<string, string> vars = 3;
  string prompt = 4;               // the task prompt given at spawn
  map<string, string> extra_labels = 5;
  string explicit_cwd = 6;
  int64 spawned_unix_ms = 7;
}
message SpawnRole {
  string role = 1;
  map<string, string> vars = 2;
  string cwd = 3;                  // explicit override; empty: role's cwd, else from_dir
  string from_dir = 4;             // the client's cwd (project lookup, fallback cwd)
  string name = 5;                 // empty: the role's pattern, else 0052's default
  map<string, string> labels = 6;  // extra labels, on top of the role's
  string prompt = 7;               // the task prompt, after the instructions
  uint32 cols = 8; uint32 rows = 9; bool attach = 10;
  AgentPriority priority = 11;
  bool new_worktree = 12;          // GUI/CLI choice; OR-ed with the role's `worktree`
  string worktree_base = 13; string worktree_branch = 14;
}
```

Fields added to existing messages: `PendingSpawn.role = 9` (the role name, so the approval card says "wants to start a *coder*"), `Restarted.note = 4` (§3's fallback note). The exact layout inside the block is the builders' call, except for `RoleSnapshot`, which B stores and D reads.

### 3. Spawning a role (workstream B, ADR 0133)

**The daemon resolves.** `SpawnRole` is handled in a new `fleetd/src/server/role.rs`, on a blocking thread for the file reads:

1. **Resolve** `role` from the lookup dir (§1). Unknown → `unknown role "x" (fleet role list shows the roles)`. A load error → that error.
2. **`spawnable_by`** (§5) against the caller. A refusal is `forbidden:` (CLI exit 3).
3. **Variables:** check and substitute (§1).
4. **cwd:** `SpawnRole.cwd`, else the role's `cwd` (`~` expanded, project-relative resolved), else `from_dir`.
5. **Name:** `SpawnRole.name` (checked with 0052's `names::check_name`), else the role's pattern, else 0052's `names::default_name` over the built argv (the prompt included, so the task word still comes from the prompt). `fleetd` takes `fleet-client` as a normal dependency for `names`. Today it is a dev-dependency, and it adds no new crate to the binary because `fleet-node` already links `fleet-term`.
6. **Build the spawn:** `argv` = the role's `program`, then the instruction arguments (below), then the task prompt as the last argument (0084's `append_prompt`). Env is the role's `env`. Labels are the role's `labels` plus `SpawnRole.labels`, where a request label wins on the same key. Narrowing then applies as for any spawn: for an agent caller, a role label that conflicts with an inherited one is `forbidden:` and names the key, because a project role is agent-editable.
7. **Approval** (0079), for an agent caller, as for `Spawn`. The approval card shows the built command and `PendingSpawn.role`. After approval the role is **resolved again** (a cheap re-read). A spawn that no longer resolves the same way is refused with `the role changed while waiting for approval`.
8. **Spawn** through `Node::spawn_role_by(caller, SpawnAgent, RoleStamp)`. This is `spawn_by` plus the stamp. Under the spawn gate, `start` writes the agent row, `fleet.role = <name>` and the `agent_roles` row in one transaction, so no agent exists without its snapshot.

**`fleet.role`:** set by the core after narrowing. It is never inherited, because narrowing already drops `fleet.*` from the parent's labels, so a plain `fleet spawn` child of a coder has no role. `SetLabels` already refuses it: agents' `SetLabels` is `forbidden:` (`fleetd/src/scope.rs::refusal`), and the user's fails `check_label_key` in `fleet-node/src/node.rs` (reserved prefix). M4b adds tests for both with `fleet.role` specifically, and for `Spawn.labels` carrying `fleet.role`. The GUI's chips already hide `fleet.*`, and its role chip is a new, separate display (§7).

**Store, schema 14:**

```sql
CREATE TABLE agent_roles (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  role     TEXT NOT NULL,      -- = the fleet.role label
  source   INTEGER NOT NULL,   -- RoleSource
  manages  INTEGER NOT NULL,   -- RoleManages, read at the handshake (§5)
  snapshot BLOB NOT NULL       -- RoleSnapshot, prost-encoded
);
```

`replace_agent` (restart) moves the row to the successor along with the agent's other state. The handoff (0032) needs nothing extra because the row lives in the store.

**Instructions per program** (0130 §3's "small built-in table"; the M5 adapters take it over later). Matched on the basename of `program[0]`:

| Program | Arguments added | Verified |
|---|---|---|
| `claude` | `--append-system-prompt <text>` | `claude --help` on this machine (Claude Code 2.1.332): "`--append-system-prompt <prompt>` Add text to the end of the default system prompt". A first prompt is the positional argument |
| `codex` | `-c developer_instructions=<text as a TOML basic string>` | codex-rs source on `main` (not installed here). `utils/cli/src/config_override.rs` defines `-c/--config key=value`: "The `value` portion is parsed as TOML. If it fails to parse as TOML, the raw string is used as a literal" (the fallback also trims surrounding quotes). `core/src/config/mod.rs` has `developer_instructions: Option<String>`, "Developer instructions override injected as a separate message", which sits next to a separate `base_instructions` override, so the base prompt is kept. `tui/src/cli.rs`: `[PROMPT]` positional. fleetd always encodes the value as a quoted TOML string (the `toml` crate's string serializer), so it never takes the untyped fallback path |
| `omp` | `--append-system-prompt <text>` | oh-my-pi source on `main`, `packages/coding-agent/src/cli/flag-tables.ts`: `"--append-system-prompt": (result, value) => { result.appendSystemPrompt = value; }`, in `STRING_VALUE_FLAGS` (the next token is taken even if it starts with `-`). `cli/args.ts`: a plain positional is pushed to `messages`, the first prompt |
| anything else | none: the instructions become the first prompt, and a task prompt follows after a blank line, as one argument | n/a |

Not verified, so B checks it with the installed programs before merging (open question 1). It must confirm that codex's `developer_instructions` is **added** to the built-in instructions, not swapped for them (the source comment says so; the consuming code was not read), and that omp does not read an `--append-system-prompt` value that happens to name an existing file as a path (upstream pi does that). A text that is a path is very unlikely, so the table stands either way. Each finding is recorded in 0133.

**`worktree = true`** (or `SpawnRole.new_worktree`): the spawn goes through `git-worktree.new-agent` with `repo` = the resolved cwd, `slug` = the agent's name, `command` = the built argv, `name`, labels, `base` / `branch` from the request, and the workflow's usual rollback. The workflow and its `Workflow` trait do not change. The fleetd `Host` adapter (`NodeHost` in `fleetd/src/server/action.rs`) gains an optional `RoleStamp`. Its `spawn` adds the role's env and calls `spawn_role_by` (or a `spawn_for_workflow` variant with the stamp) instead of `spawn_by`. Approval then happens once, inside the host, as for any action spawn.

**Restart** (`Node::restart_with`, `fleet-node/src/node.rs`): for an agent with an `agent_roles` row, the role is resolved **again** by name, from the agent's cwd as lookup dir:

- **Found and loads:** argv, env and instructions come from the **current** definition with the snapshot's vars and prompt. cwd stays the old agent's (as today, and as `--reuse` for a worktree). Labels stay the agent's, plus current role labels for keys it lacks. A new snapshot is stored.
- **Deleted, a load error, or the current definition needs a var the snapshot lacks:** the agent is restarted **from the snapshot**, and `Restarted.note` says why (`role "coder" not found; restarted from its snapshot`). The CLI prints the note to stderr, and the GUI shows it as a toast. (0130 says "deleted"; the other two cases are open question 8.)
- **`spawnable_by`** is checked against the restarter, using the definition the restart uses. So an overseer cannot restart a user-only role's agent, even one in its reach.
- Restart still skips approval and still counts against the quotas (0079). A restarted agent without a row (no role) restarts as today.

**Duplicate** (GUI, 0084): for an agent with `fleet.role`, the sheet opens with **that role selected** and its vars and prompt filled from `ShowRole { agent_id }`'s snapshot. The current definition is then used at spawn. If the role no longer resolves, the sheet falls back to today's command prefill with a note.

**Built-ins and presets are roles:** spawning one through `SpawnRole` sets `fleet.role=claude` (or the preset's slug) like any other role, so every GUI spawn from a role button is traceable (open question 5). A plain `Spawn` with a command, from the CLI or the sheet's Command field, sets no role.

### 4. CLI (workstreams A and B)

```sh
fleet spawn --role <name> [--var k=v]… [--cwd D] [--name N] [--label k=v]… [--priority …] [--worktree [--base REF] [--branch B]] [prompt…]
fleet role list [--cwd D] [--json]
fleet role show <name> [--cwd D] [--json]
fleet role show --agent <id|name> [--json]
```

- `--role` and a command are mutually exclusive. With `--role`, the positional words are the **prompt**, joined with spaces into one argument. `--var` without `--role` is a usage error (exit 2). The CLI sends `from_dir` = its cwd and `cwd` only when `--cwd` is given (made absolute as today). It does **not** generate the name, because the daemon does that for a role spawn.
- `fleet role list`: `NAME SOURCE PROGRAM VARS DESCRIPTION`, sorted by source, then name. A load error replaces the description with `error: …` (in red on a terminal). A shadowed role shows `(shadowed by user)`. A footer names the checkout used for project roles, or says there is none. Exit 0 even with load errors (they are data). `--json` prints the `RoleList`.
- `fleet role show <name>`: the definition, its file, the instructions text, and the vars. `--agent`: the snapshot (role, source, vars, prompt, substituted instructions, when spawned) and whether the current definition has changed since.
- Exit codes as in M3: 0 ok, 1 not found / unknown role, 2 usage or other error, 3 forbidden.
- Module `fleet-cli/src/role.rs`. `spawn --role` lives there too, and `main.rs` only dispatches. A is responsible for `role list/show`; B is responsible for `spawn --role` and `show --agent`.

### 5. Scoping (workstream C, ADR 0134)

**`spawnable_by`** (B, `fleet_node::roles::may_spawn`, a pure function):

| Role's `spawnable_by` | User | Agent with `fleet.role = r` | Agent without a role |
|---|---|---|---|
| `"any"` (default) | yes | yes | yes |
| list containing `"user"` | yes | if `r` is listed | no |
| list without `"user"` | **no** (`forbidden: role x is spawnable only by …`) | if `r` is listed | no |

The caller's role is the one in **its snapshot** (`agent_roles`), read once at the handshake with `manages`, not from the label alone. That makes it possible to match names by source (open question 4: a name in a **user** role's list matches only an agent whose own role came from the user's side, so a project role called `overseer` cannot stand in for the user's).

**`manages = "fleet"`: one new branch in the existing checks.** `fleet_node::scope` gains:

```rust
pub enum Reach { Descendants, Fleet }
impl Tree {
    /// D(a), or for Fleet every agent except `a` itself and the user's root shells (0072 amendment).
    pub fn reachable(&self, a: u64, reach: Reach) -> HashSet<u64>;
    pub fn reaches(&self, a: u64, reach: Reach, id: u64) -> bool;
}
impl Node { pub fn reach(&self, a: u64) -> io::Result<Reach>; } // agent_roles.manages; no row = Descendants
```

The reach is fixed for an agent's life, because its snapshot never changes while it runs. That fits 0072's "identity is fixed for the connection's lifetime" and the per-connection cache in `fleetd/src/scope.rs`. Every place that asks "is `id` in D(a)?" asks `reaches` instead:

| File | Function | Change |
|---|---|---|
| `fleet-node/src/scope.rs` | `Tree` | `Reach`, `reachable`, `reaches` (Tree's members already carry labels for `is_root_shell`) |
| `fleet-node/src/node.rs` | `Node::list_for` | `descendants(a)` → `reachable(a, reach)` |
| `fleet-node/src/node.rs` | `Node::forget_by` (`exited_only` branch) | same |
| `fleet-node/src/node.rs` | `Node::resolve_caller` / new `Node::reach` | the handshake reads the reach with the caller |
| `fleet-node/src/node/mailbox.rs` | send recipient check (`tree.is_descendant(a, id) \|\| parent`) | `reaches \|\| parent`: an overseer may message every agent (0130 Consequences). The user stays reachable through `to_user` as today |
| `fleet-node/src/node/mailbox.rs` | broadcast filter | `--label` selects within the reach. `--children` / `--descendants` keep their literal meaning |
| `fleet-node/src/node/mailbox.rs` | `is_target` (Wait with no ids) | `reaches`: an overseer's bare `fleet wait` covers every agent |
| `fleetd/src/scope.rs` | `View`, `Scope::new`, `warm`, `sees`, `sees_now`, `learn` | `View` keeps the `Reach`; reads use `reachable`. The cache logic is unchanged: for `Fleet`, an id's answer also never changes (root-shell-ness is fixed at spawn) |
| `fleetd/src/scope.rs` | `refusal` | wording `agent N is not in agent a's reach` for `Fleet` callers; the table is otherwise unchanged. **`SetLabels` stays refused for every agent**, overseer included (0130 §4: it cannot change `fleet.*`, and M4b does not open the other labels either) |
| `fleetd/src/server.rs` | event forwarders (exited, removed, activity) | unchanged code: they ask `Scope`, which now answers for the reach |
| `fleetd/src/server/lease.rs` | release of a lease held by another agent (`scope.sees(h)`) | unchanged code, widened through `Scope` |
| `fleetd/src/server/action.rs` | `NodeHost::set_labels` (`is_descendant`) | `reaches` (still only the workflow's own prefix). `list_agents` goes through `list_for`, so `agent` params in `fleet-workflow/src/params.rs` widen with no change there (a test proves it) |
| `fleet-node/src/node.rs` | `admit_spawn_owned` | unchanged: a restart of a non-descendant counts under that agent's own parent; an overseer's spawns are its children |

**What `Fleet` still cannot do** (tests for each): approve spawns, answer questions, read fleetd's log, restart the daemon, use the node primitives, search all output, change labels, act on the user's root shells, act on itself, spawn or restart a role whose `spawnable_by` does not name it, or `prune` / `--force` in git-worktree. Spawn approval and quotas apply to its spawns as to any agent's.

**Other nodes:** `Fleet` means "every agent on this daemon". Before M6 there is no other daemon in its scope (open question 2).

### 6. Save as role (workstream A daemon side, D GUI side)

0130 puts `SaveRole` in M4c with the editor. M4b needs a write path for Save as role…, which must also work for an ssh target, so **M4b brings `SaveRole` forward in a narrow form** (open question 7):

- **User only** (agents: `forbidden: agents cannot write roles`), **user source only** (project saves come with the M4c editor), **create only** unless `replace` is set. An existing name returns `role "x" exists` so that the GUI can ask "Replace?".
- The daemon builds the TOML from `RoleSpec` in 0130's field order, and writes `<name>.md` next to it when `instructions` is non-empty (`instructions = "<name>.md"`). Both files are checked with the §1 loader **before** anything is written. Both are written atomically (temp file and rename, in that folder), and `roles/` is created if it is missing. The `.md` is written first, so a half-done save never leaves a role that points at a missing file.
- Comments in an existing file are not kept on `replace`; the GUI's confirmation says so. The M4c editor brings `toml_edit` round-tripping.

### 7. GUI (workstream D, ADR 0135)

**Roles replace presets.** `core::presets` becomes `core::roles`. It builds a list model from `RoleList` (grouping, the usable filter: no error and not shadowed, titles, the var fields, the sheet prefill, and the chooser's request). The GUI's own `PATH` detection and `[[gui.presets]]` reading move to the daemon. They stay in `core::roles` **only** as the fallback for a daemon that answers `ListRoles` with "empty request". `AppState::presets` becomes `AppState::roles`, fetched per target on first use (the sheet, the chooser, the palette or Settings opening), never at launch, and fetched again each time one of those opens (cheap). This keeps 0084's "a hand edit takes effect at the next open".

**New agent sheet:**
- A row of **role buttons** (title; hover shows the description and source). Clicking a role **selects** it rather than filling the Command field. The sheet shows the role's command read-only (`claude · instructions · cwd`), one text field per var (required; Spawn is disabled until all are filled), Prompt, Name (the role's pattern, shown as the placeholder, or the generated name), extra Labels, the folder (the role's `cwd` as the placeholder), and New worktree (checked and locked when the role says `worktree = true`). Spawn sends `SpawnRole`.
- **"Edit as command"** on a selected role leaves the role behind: it fills Command and Labels from the role, as presets did, and Spawn becomes a plain `Spawn` with no `fleet.role`.
- Roles with a load error are not buttons. A "1 role has errors · Settings" note links to Settings › Roles.
- Project roles of the sheet's folder are fetched again when the folder changes (debounced to the field's commit, not per keystroke).

**Split chooser** (rows 4–9 = the first six usable roles): a role **without vars** starts at once in the chooser's folder, as presets did. A role **with vars** is shown as `Coder…` and opens the New agent sheet with the role selected and the caret in its first var field (0130 open item 3, open question 3).

**Palette:** "New <title>…" per usable role (`Entry::Role`, which replaces `Entry::Preset`) opens the sheet with the role selected. Recents remember a role by **name**, not index, which fixes 0084's index-drift note.

**Settings › Roles** (replaces the preset list in Settings › Agents): read-only, grouped **User**, **Project** (`<checkout>`, for the folder of the focused pane's agent, else the most recent folder, with a folder pop-up to pick another recent one), **Built-in**, and **Presets** (with the deprecation note "`[[gui.presets]]` is read as roles; move them to `~/.fleet/roles/`"). Each row shows title, program, vars, `spawnable_by` and `manages` (an "manages the fleet" badge), and source path. A load error shows in red under its row, and a shadowed role is dimmed with "shadowed by …". There is a "Reveal in Finder" for the roles folder (local target only). Opening the section fetches `ListRoles` again.

**Save as role…**: in the sidebar row menu, the pane menu, the palette (`fleet::SaveAsRole`, unbound, on the focused pane's agent) and the New agent sheet (a button next to Spawn). It opens a small sheet with these fields:
- Name: from the agent's `name` with its animal suffix dropped, else its task word, checked as a role name.
- Description.
- Command (editable: the agent's argv, or the sheet's Command).
- Instructions (multi-line): the sheet's Prompt, or for a running agent empty. A first prompt sits in its argv, and guessing which argument it was is not worth the risk, so the user moves it.
- Folder: a "Use this folder" checkbox that sets `cwd`.
- Labels: without `name` and `fleet.*`.
- For an agent that already has a role: prefilled from its snapshot instead, under the name `<role>-copy`.

Save sends `SaveRole`. An existing name asks "Replace? Comments in the file are lost". On success it shows a toast with "Show in Settings".

**Role chip:** an agent's sidebar row and pane header show its `fleet.role` as a chip, styled apart from the user's label chips, and the graph card shows it under the name. The sidebar filter matches `role:<name>` (`core::sidebar::query_matches`).

**Approval card** (0079): "*parent* wants to start a **coder**" when `PendingSpawn.role` is set.

### 8. Skill, README, plan (workstream E)

The skill (`fleet-cli/src/skill.rs`) gains a short **Roles** section:
- Prefer `fleet spawn --role <r> --var …` when `fleet role list` shows a fitting role.
- `fleet role show --agent $FLEET_AGENT_ID` tells an agent its own role.
- Do not edit `~/.fleet/roles/`. Project roles in `.fleet/roles/` are ordinary repository files, changed by PR like code.
- A `forbidden: … spawnable only by …` means: ask your parent or the user.
- An overseer (`manages = "fleet"`) still never approves spawns or changes labels.

README: a Roles section with an overseer example. `docs/plan.md`: M4b done.

**Example overseer**, for the README, the docs and the end-to-end test. It is not shipped (0130: no opinionated roles):

```toml
# ~/.fleet/roles/overseer.toml
description  = "Oversees the fleet: briefs workers, reviews, never merges"
program      = ["claude"]
instructions = "overseer.md"
cwd          = "~/Developer/fleetd"
name         = "overseer"
spawnable_by = ["user"]
manages      = "fleet"
```

## Tests

- **A, loader (pure, `RoleFs` fake):** every check in §1 has a passing case and a failing case with its exact message. Also:
  - precedence and shadowing across all four sources;
  - preset slugs and titles, a preset whose name collides with a file;
  - `presets = []` turns built-ins off;
  - var substitution only for declared names, literal `{…}` kept, `{n}` allocation against a live-name set;
  - the instructions file next to the role, `..` refused, the 64 KiB cap;
  - checkout detection with a `.git` file (linked worktree) and a `.git` dir;
  - one broken file among good ones;
  - `manages = "fleet"` in a project role, and in a user role with `spawnable_by = "any"` or `["user", "x"]`.
- **A, protocol and CLI:** `ListRoles` / `ShowRole` against a temp state dir and a temp repo. `fleet role list --json` round-trips. Old-daemon "empty request" handling. `SaveRole` writes, refuses an existing name without `replace`, refuses invalid specs before writing, and refuses agents.
- **B, spawn:** `SpawnRole` builds the exact argv for claude, codex (the TOML-quoted value round-trips through `toml::from_str` for quotes, newlines and backslashes), omp, and an unknown program (instructions + prompt as the first argument). Also:
  - name pattern and default name;
  - missing and unknown vars;
  - env merge, and `FLEET_*` refused;
  - `fleet.role` set; `SetLabels`/`Spawn` with `fleet.role` refused for user and agent;
  - narrowing conflict with a role label;
  - the snapshot stored in the same transaction (a failed spawn leaves no row);
  - approval shows the role, and re-resolution after approval;
  - `worktree = true` through the fake and the real git-worktree host with rollback on refusal;
  - restart from the current definition, from the snapshot (deleted, broken, new var) with the note;
  - `spawnable_by` at spawn and at restart;
  - schema 13 → 14 migration.
- **C, scope:** a `Fleet` agent lists, screens, reads history of, messages, waits on, sends input to, kills, restarts (allowed roles) and forgets agents outside its subtree. It gets their events. It is refused on root shells, on itself, and on every row of §5's "still cannot" list. A `Descendants` agent behaves exactly as in M3 (the M3 suite runs unchanged). `agent` params of git-worktree actions accept non-descendants for a `Fleet` caller. The cache answers stay stable across spawns.
- **D, GUI (core, gpui-free):**
  - the role list model from `RoleList` fixtures (grouping, usable filter, errors);
  - sheet state with vars (Spawn enabled only when complete) and "Edit as command";
  - the chooser's choice for roles with and without vars;
  - palette entries by name;
  - the Save-as-role field model (name from agent name, prefill from snapshot);
  - the old-daemon fallback to local presets.
  App tests: the sheet sends `SpawnRole`, the chooser spawns or opens the sheet, Settings renders errors.
- **End to end (E, or B's last PR):** with a temp state dir, a user `overseer` (fleet) and a project `coder` (`spawnable_by = ["user", "overseer"]`, var `issue`):
  - the user spawns the overseer;
  - the overseer (token-identified fake agent) spawns a coder with `--var issue=1`, lists a user-started agent it did not spawn, messages it and kills it;
  - it cannot spawn another overseer;
  - a plain agent cannot spawn either role.

## Performance (0014)

- **No new hot path.** Role files are read only by `ListRoles`, `ShowRole`, `SpawnRole`, `SaveRole` and the restart of a role agent, each on a blocking thread, bounded by §1's caps, never on the PTY output path, never at idle or at startup. The GUI fetches roles on first use, not at launch, so `gui_cold_start_ns` does not move.
- **The scope branch:** an agent connection's handshake adds one indexed `agent_roles` read (agents only; the user's path does not touch it, as 0072's amendment requires). `Fleet` answers come from the same per-connection cache. Nothing changes for the user's connections or for the flood metrics, which run as the user.
- **Spawn latency:** a role spawn adds a few small file reads before the existing spawn path. That is not gated, and `daemon_flood50_wall_ns` uses plain `Spawn` and does not change.
- **No new benchmarks are proposed** (open question 9). If the user wants one, `role_spawn_roundtrip_ns` (wall: `SpawnRole` of a user role with a 4 KiB instructions file and `/bin/true` as program, idle daemon; budget 50 ms) is the natural candidate.

## Workstreams, waves and agents

Each workstream is one agent in its own worktree (`fleet wt new` from the overseer), branched from `main`, with its ADR number and proto/schema numbers pre-assigned, opening one PR with `Closes #N`.

| Wave | Workstream | Depends on | Model | ADR |
|---|---|---|---|---|
| 1 | **A. Role files, loader, read requests, proto** (§1, §2, §4's `role list/show`, §6's `SaveRole`): `fleet_node::roles` (loader, checks, precedence, presets and built-ins, substitution, `may_spawn`, the instruction table and argv builder as pure functions), **all M4b proto** (115–124 and the two added fields), `ListRoles` / `ShowRole` by name / `SaveRole` handlers in `fleetd/src/server/role.rs`, `fleet-cli/src/role.rs` | — | Opus | 0132 |
| 1 | **C. `manages = "fleet"` scope** (§5's table): `Reach`, `Tree::reachable/reaches`, every call site listed, against `Node::reach` that returns `Descendants` until B stores roles. Tested through a `#[cfg(test)]` setter that marks an agent `Fleet` | — | Opus | 0134 |
| 2 | **B. Spawning a role** (§3, §4's `spawn --role` / `show --agent`, §5's `spawnable_by`): `SpawnRole`, `RoleStamp`, `spawn_role_by`, `agent_roles` (schema 14), `Node::reach` from the table, approval integration, the worktree path through `NodeHost`, restart re-resolution and snapshot fallback, the per-program flag verification recorded in 0133 | A (proto, loader), C (`Node::reach`) | Opus | 0133 |
| 2 | **D. GUI** (§7): `core::roles`, sheet, chooser, palette, Settings › Roles, Save as role…, Duplicate via snapshot, role chip, approval card, old-daemon fallback. Built against A's proto with `RoleList` fixtures, and wired to `SpawnRole` when B merges | A | Opus | 0135 |
| 3 | **E. Skill, README, plan, end-to-end test** (§8, Tests), plus follow-ups from waves 1–2 | B, C, D | Sonnet | 0136 if needed |

- **Why these models:** A defines the file format's checks (a fail-open bug there is a security bug) and the proto that B and D build on. C changes M3's security code. B combines the spawn path, approval, restart and a workflow. D is a large GUI change under the cold-start gate. Those four get Opus. E is docs and one test, so Sonnet.
- **File overlap:**
  - **A and C** (wave 1) barely overlap. A adds files (`fleet-node/src/roles/`, `fleetd/src/server/role.rs`, `fleet-cli/src/role.rs`) plus additive lines in `fleet.proto`, `fleetd/src/server.rs` (dispatch) and `fleetd/src/scope.rs` (`refusal` rows for the new kinds). C edits `fleet-node/src/scope.rs`, `node.rs` (`list_for`, `forget_by`, `resolve_caller`), `node/mailbox.rs`, `fleetd/src/scope.rs` (`View`, `sees*`) and `fleetd/src/server/action.rs`.
  - **The one shared file is `fleetd/src/scope.rs`.** A only adds match arms in `refusal`, and C changes `View` and the `sees*` methods. Expect a trivial merge.
  - **B and D** (wave 2): B is in `node.rs` (`start`, `restart_with`), `store.rs` (schema 14), `server/role.rs` and `server/action.rs` (`NodeHost`). D is in `fleet-gui` only. There is no overlap.
  - **B and C** both touch `node.rs` (`resolve_caller`/`reach` vs `start`/`restart_with`) and `server/action.rs` (`set_labels` vs `spawn`). C merges first (wave 1), and B builds on it.
- **Wave 1** starts when this spec is merged. **Wave 2** starts when A and C are merged. D may start on A's branch before A merges if the overseer judges the proto stable.
- **Numbers:** ADRs 0131 (this PR), 0132 A, 0133 B, 0134 C, 0135 D, 0136 E, and 0137–0139 spare for amendments. Proto: A writes all of 115–124. Schema: B takes 14. The overseer renumbers at merge time if M4 follow-ups take 14 first.

## Decided here (within 0130)

- Roles live in `fleet_node::roles`, are pure over a `RoleFs` trait, and are read on demand, never watched.
- Precedence is user file > preset > built-in > project. Project roles only add new names.
- Unknown keys, a bad instructions path and over-cap files are load errors (fail closed).
- `{var}` substitution touches declared vars only. `{n}` in `name` numbers for uniqueness.
- The lookup dir for project roles is the explicit cwd, else the client's `from_dir`, and the checkout is the nearest `.git` entry.
- The daemon expands the name for role spawns. `fleetd` uses `fleet-client::names` as a normal dependency.
- Instructions: claude `--append-system-prompt`, codex `-c developer_instructions=<TOML string>`, omp `--append-system-prompt`. Otherwise they go into the first prompt.
- The snapshot is stored per agent in `agent_roles` (schema 14), in the same transaction as the agent row.
- Restart re-resolves by name, keeps cwd and labels, re-applies the role's env, and re-checks `spawnable_by` against the restarter.
- The reach is `Descendants | Fleet`, read once at the handshake. Every D(a) check becomes `reaches`. `SetLabels` stays refused for all agents, overseer included.
- `SaveRole` comes forward to M4b as user-only, user-source, create-or-replace. Delete and project saves stay M4c.

## Left to the builders

- Exact proto layout inside 115–124 (except `RoleSnapshot`) and message names.
- The loader's internal types and the `RoleFs` trait shape.
- How `fleet role list` colours and widths look; whether `role show` pages.
- The sheet's exact layout of var fields and the role chip's style.

## Open questions for the user

**Answered 2026-11-29:** the user accepted the recommended answer to every question below (recorded in [0131](../../decisions/0131-m4b-roles.md)). Items 1–3 are 0130's open items.

1. **codex and omp flags** (0130). **Recommended:** codex `-c developer_instructions="<text>"` (added as a separate developer message, keeping codex's own instructions; `model_instructions_file` would *replace* them), and omp `--append-system-prompt "<text>"`. Both were verified in their sources on `main`, because neither program is installed on this Mac. Workstream B confirms both with installed binaries before merging and records the versions in 0133. Should B instead pin them in a config table (`[roles.programs.codex] instructions_flag = …`) so a CLI change needs no fleetd release?
2. **`manages = "fleet"` and other nodes before M6** (0130). **Recommended:** no. "Fleet" means the agent's own daemon until M6 designs cross-node scope with the controller. Nothing in M4b can reach another node anyway.
3. **Variables in the split chooser** (0130). **Recommended:** a role with vars is listed as `Title…` and opens the New agent sheet with the role selected and the caret in its first var field. A role without vars starts at once, as presets do.
4. **How `spawnable_by` names match.** **Recommended:** a name in a **user** role's `spawnable_by` matches only agents whose own role came from the user's side (user file, preset or built-in). A name in a project role's list matches any source. Without this, a repository's `.fleet/roles/overseer.toml` cannot shadow the user's (§1), but on a machine with no user `overseer` it could start agents that a user role reserves for "overseer". Or match by name only, as 0130's text reads?
5. **Built-in and preset spawns get `fleet.role`.** **Recommended:** yes. Clicking "Claude" sets `fleet.role=claude`, so the GUI's role buttons all behave alike (snapshot, Duplicate, `role show --agent`). Or keep those plain spawns with no role?
6. **Presets on remote targets.** The daemon reads its own `config.toml`, so over ssh the GUI shows the remote host's `[[gui.presets]]` (usually none) and the remote `PATH`'s built-ins, not the Mac's presets. **Recommended:** accept it (roles are the daemon's, by 0130) and keep the GUI's local presets only as the fallback for an old daemon.
7. **`SaveRole` in M4b.** 0130 puts it in M4c, but Save as role… (M4b) must write a file, also for ssh targets. **Recommended:** bring a narrow `SaveRole` forward (user only, user roles only, create or replace). Or have the GUI write local files directly in M4b and disable Save as role for remote targets until M4c?
8. **Restart when the current role is broken or needs a new var.** 0130 says to fall back to the snapshot when the role was deleted. **Recommended:** the same fallback for a load error or a var the snapshot lacks, with a note in `Restarted.note`. Or refuse the restart and show the error?
9. **Benchmarks.** **Recommended:** no new metric. Nothing new is on a hot path, and the existing gates should not move. Or add `role_spawn_roundtrip_ns` (wall, budget 50 ms)?
