# 0131 — M4b "Roles": role files, `fleet spawn --role`, `fleet.role` and the fleet scope

**Status:** accepted · 2026-11-29. This is the overseer's design for M4b, which implements [0130](0130-roles-v1.md). The detailed design and the work breakdown are in [the M4b spec](../superpowers/specs/2026-11-29-m4b-roles-design.md). The user accepted every recommended answer to the spec's open questions (below).

**Implements:** [0130](0130-roles-v1.md) §1–§4 and §5's read-only list and Save as role. It does not re-decide them.

**Builds on:** [0084](0084-gui-command-presets.md) (presets, now read as roles), [0072](0072-agent-identity-by-session.md) (caller identity), [0033](0033-satellite-milestone.md) / [0034](0034-agent-communication.md) (descendant scope, mailbox), [0079](0079-spawn-approval.md) (approval), [0052](0052-agent-names.md) (names), [0090](0090-m4-workflows.md) (git-worktree, the workflow host).

**Reserves:** ADRs 0132 (A: role files and loader), 0133 (B: spawning a role), 0134 (C: the fleet scope), 0135 (D: GUI), 0136 (E: skill, README, if needed), and 0137–0139 spare. Protocol field block 115–124 in `Request`/`Response`, and `SCHEMA_VERSION` 14 (`agent_roles`).

## Decision (summary; the spec has the details)

- **Loading:** `fleet_node::roles` loads role files on demand, with no watchers and nothing at startup. The sources are user files (`<state_dir>/roles/`), `[[gui.presets]]`, built-in program defaults, and project files (`<checkout>/.fleet/roles/`, where `<checkout>` is the nearest `.git` entry at or above the spawn's cwd). On a name clash, user > preset > built-in > project. A bad file is listed with its load error. Unknown keys are errors.
- **Protocol:** `ListRoles`, `ShowRole` (by name or by agent), `SaveRole` (brought forward from M4c in a narrow form: user only, user roles only) and `SpawnRole`. The daemon resolves the role, checks `spawnable_by`, substitutes declared `{var}`s, numbers `{n}` in name patterns, builds the argv and runs the normal spawn path (narrowing, quotas, approval). It sets `fleet.role` and stores a `RoleSnapshot` in the same transaction.
- **Instructions:** claude `--append-system-prompt <text>`, codex `-c developer_instructions=<TOML string>`, omp `--append-system-prompt <text>`. For any other program they become the first prompt, and a task prompt always comes after them. The codex and omp flags were checked in their sources; workstream B confirms them with installed binaries.
- **Restart** re-resolves the role by name and uses its current definition, falling back to the snapshot (with a note) when the role is gone or broken. It re-checks `spawnable_by` against the restarter. **Duplicate** opens the sheet with the role and the snapshot's vars.
- **Scope:** `fleet_node::scope::Reach { Descendants, Fleet }` is read once at the handshake from the caller's snapshot. Every D(a) check becomes `Tree::reaches`, and the spec lists each call site. `Fleet` excludes the agent itself and the user's root shells. `SetLabels` stays refused for every agent.
- **GUI:** roles replace presets in the New agent sheet, the split chooser (a role with vars opens the sheet) and the palette (entries by role name). Settings › Roles lists roles read-only with load errors. Save as role… writes a user role through `SaveRole`. An agent's role shows as a chip.
- **Perf:** no new hot path and no new benchmark proposed. The GUI fetches roles on first use, never at launch.

## The user's answers (2026-11-29)

The user accepted the spec's recommended answer to all nine open questions:

1. Instructions flags are built in (codex `-c developer_instructions=…`, omp `--append-system-prompt`), not a config table; B confirms them with installed binaries and records the versions in 0133.
2. `manages = "fleet"` means the agent's own daemon until M6.
3. In the split chooser, a role with vars is `Title…` and opens the New agent sheet; a role without vars starts at once.
4. A name in a user role's `spawnable_by` matches only agents whose role came from the user's side (user file, preset, built-in); a name in a project role's list matches any source.
5. Built-in and preset spawns get `fleet.role`.
6. Over ssh the GUI shows the remote daemon's roles; local presets are only the fallback for an old daemon.
7. A narrow `SaveRole` (user only, user roles only, create or replace) comes forward to M4b.
8. Restart falls back to the snapshot, with a note in `Restarted.note`, when the role is deleted, fails to load, or needs a var the snapshot lacks.
9. No new benchmark.

## Consequences

- At the end of M4b the user can run an overseer from a role file: `fleet spawn --role overseer`. That overseer manages every agent on the daemon, and no agent can start it.
- M4c's editor builds on `SaveRole` (it adds project saves, `DeleteRole` and comment-preserving edits). M5b's supervision and M7b's grants and queues add role keys. Older daemons refuse files with those keys, because unknown keys fail to load.
- `[[gui.presets]]` is deprecated but keeps working, now read by the daemon. Over ssh, the GUI shows the remote host's roles.
