# 0132 — Role files and the loader (M4b workstream A)

**Status:** accepted · 2026-11-29

**Implements:** [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md) §1, §2, §4 (`fleet role list/show`) and §6 (`SaveRole`), under [0130](0130-roles-v1.md) and [0131](0131-m4b-roles.md). It does not re-decide them; this records what the builder chose where the spec left it open.

## Decision

- **`fleet_node::roles`** holds the loader, the checks, precedence, presets and built-ins, `{var}` substitution, `{n}` numbering, `may_spawn`, the instruction table and the argv builder, all pure over a `RoleFs` trait (`read` capped, `list` capped, `exists`, `is_file`) with `RealFs` and `FakeFs`. `RealFs::read` opens with `O_NONBLOCK` and refuses anything but a regular file, so a FIFO named `x.toml` in a repository cannot hang a blocking thread.
- **Reads are confined.** Role files must be inside their folder: the user roles folder, or for project roles the checkout. Instructions must be inside the role file's folder. A symlink as the last component is refused (`O_NOFOLLOW`). The path of the file actually opened (`F_GETPATH`, or `/proc/self/fd` on Linux) must also be under the folder's real path, which catches a symlinked folder on the way without a check-then-open race. Without this, an agent-editable project role with `instructions = "s.md"` and `s.md -> ~/.aws/credentials` would hand the file to `ShowRole`, which agents may call. The user's roles folder may itself be a link (dotfiles), because the folder's real path is the root. `config.toml` is not confined. `fleetd/src/server/role.rs` calls it on the blocking pool for `ListRoles`, `ShowRole` (by name) and `SaveRole`.
- **Role files are parsed as a `toml::Table`, not through serde**, so every check has its own message and unknown keys are found before anything else is read. The first error is the load error; the fields that could still be read stay in the partial `RoleSpec` the listing shows.
- **Fail closed, beyond the spec's list:**
  - A broken role still takes its name: it shadows lower sources. Breaking the user's `overseer.toml` therefore never lets a repository's `overseer` take its place.
  - If the user roles folder is there but cannot be listed (not a folder, no permission, over 500 entries), no project roles are read, and `RoleList.errors` says why. With the user's names unknown, a project role could otherwise take one of them.
  - A role that fails to load reports `manages = "descendants"`, whatever its file says.
  - `spawnable_by` refuses `"any"` inside a list, an empty list and duplicates. `manages = "fleet"` therefore means exactly `spawnable_by = ["user"]`.
  - `env` values and `program` words may not contain NUL.
  - `[[gui.presets]]` entries get the same checks as role files: unknown keys, an empty command, a `name` or `fleet.*` label, and a second preset with the same slug are load errors. 0084's GUI dropped such labels without a word. The user's current config has no presets.
- **The name check:** `name` is checked at load with 0052's `names::check_name`, with every declared var replaced by `x` and `{n}` by `1`. For this, `fleet-node` depends on `fleet-client`. That adds no crate to the binaries, because `fleet-client` needs only `fleet-proto`, `fleet-term`, `bytes` and `tokio-util`, which `fleetd` already links. An undeclared `{x}` in `name` stays literal, as in instructions. Only the pattern's own `{n}` is numbered: a `{n}` inside a var's value stays literal.
- **Listing-level problems** go in a new `RoleList.errors` field (4): `config.toml` unreadable or not TOML, `gui.presets` not an array, a roles folder with more than 500 entries. A broken `config.toml` keeps the built-ins (they grant nothing); a `presets` key, even a broken one, turns them off. A file over 256 KiB, or one that is not UTF-8, is a load error on its own row.
- **Instructions text:** a file under the role's folder (subfolders allowed; no absolute path and no `..`), read at load with a 64 KiB cap. Inline `instructions_text` has the same cap. codex's value is `toml::Value::String`'s encoding, which may be a literal (`'…'`) string. That is still a quoted TOML string, and a test round-trips it through `toml`.
- **Listing order:** by source in the proto's order (user, project, built-in, preset), then name. That is also the GUI's grouping. Precedence is separate: user > preset > built-in > project.
- **Protocol:** all of M4b's proto is in 115–118: `ListRoles`/`RoleList`, `ShowRole` (oneof `name` | `agent_id`, plus `from_dir`)/`RoleDetail`, `SaveRole`→`Ack`, and `SpawnRole`. There is also `PendingSpawn.role = 9` and `Restarted.note = 4`. 119 is held for M4c's `DeleteRole`, and 120–124 are spare. `RoleSnapshot` is laid out as the spec has it. The large variants are boxed, so `Frame` stays at its size.
- **Scope rows** (`fleetd/src/scope.rs::refusal`): `ListRoles` and `ShowRole` by name are open to agents. `ShowRole { agent_id }` needs the agent in the caller's reach. `SaveRole` is `forbidden: agents cannot write roles`. `SpawnRole` passes to its handler, which checks `spawnable_by` (workstream B).
- **Until workstream B lands:** `SpawnRole` answers `this fleetd cannot spawn roles yet`, and `ShowRole { agent_id }` answers `agent N has no role`.
- **`SaveRole`** builds the file in 0130's order and leaves defaults out (`spawnable_by = "any"`, `manages = "descendants"`, `worktree = false`). It checks the file and the `.md` with the loader before writing. Both files are then staged as hidden temp files in `roles/` and put in place `.md` first.
  - **Create** (no `replace`) hard-links each one into place. `link()` fails if the name exists, so two concurrent saves have one winner, and an existing `<name>.md` (perhaps another role's `instructions`) is never overwritten.
  - **Replace** renames each one over the old file. The old `.md` is kept aside until the `.toml` is in place, and restored if that rename fails, so the old role never ends up with the new instructions. A `<name>.toml` or `<name>.md` that is a symlink is refused.
- **CLI:** `fleet role list [--cwd D] [--json]` and `fleet role show <name> [--cwd D] [--json]` (`fleet-cli/src/role.rs`). `--json` names the enums (`"source": "project"`). The text output escapes control characters in repository-controlled text, as `fleet inbox` does. Instructions keep their newlines and tabs. An M4 daemon's "empty request" becomes "the daemon is too old for roles".

## Consequences

- Workstream B builds `SpawnRole` from `roles::resolve`, `check_given_vars`, `expand_name`, `may_spawn` and `build_argv`, without touching the loader.
- Workstream D reads `RoleList` (with `errors`) and writes through `SaveRole`.
- Existing `[[gui.presets]]` with an extra key or a `name` label now show a load error in Settings and the CLI, where the GUI used to quietly drop the extra key or label.
