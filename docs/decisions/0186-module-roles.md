# 0186 — Module roles

**Status:** accepted · 2026-12-02 (M5.1 slice 10, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Builds on:** [0180](0180-modules.md), the [modules spec](../superpowers/specs/2026-12-02-modules-design.md) §4, [0181](0181-module-toml-schema-1.md) (`roles = [...]`) and [0182](0182-module-install-and-trust.md) (the pinned hash).

**Amends:** [0132](0132-role-files-and-loader.md) (sources, precedence, who may set `manages`).

## Context

ADR 0180 lets a module ship role files and ranks them below the user's own and above built-in and project roles. It leaves open how they are read, what a module role may grant, and what happens when a module cannot be loaded.

## Decision

1. **A fifth source, `module`** (`ROLE_MODULE = 5`, and `RoleInfo.module` names the module). Precedence on a name clash: user > preset > **module** > built-in > project. Between two modules with a role of one name, the first by module name wins; the other is listed as shadowed. `fleet role list`, `fleet role show` and `--agent` say `module <name>`; the GUI groups them under Modules.
2. **Which roles.** Those of every installed module whose record is `enabled` (the `modules` table, 0182 §5), read when a request needs roles, as every role file is. A disabled or removed module contributes nothing. Roles are read from the same records the live registry is built from, not from the registry itself, so `fleet module disable` takes a module's roles and actions away together, and with no enabled module the only added work is one store query.
3. **Read from the hashed bytes.** The folder is hashed once against the record, and `module.toml`, the role files and their instructions (only `module.toml` and the role files' folders are kept) are parsed from the bytes that went into the hash (0182's consequence for slice 3 applies here too). A file edited right after the check is never used.
4. **The file.** A `roles` entry is a role file (0130 §1) whose name is its file stem; it must end in `.toml`. `instructions` is read from the role file's folder inside the package. `cwd` is absolute or `~/…`, as for a user role.
5. **Reach (the user's answer, 2026-12-02: "allow project, never fleet").** A module role may set `manages = "project"`, under the same rule as a user role (`spawnable_by` not `"any"`). It may never set `manages = "fleet"`. Install approval shows capabilities, not roles, so this is not something `fleet module add` asks about today.
6. **The user's side.** A module is installed only by the user, so its roles count as user-side (0130 §4, 0133): a `spawnable_by` name in a user-side role matches an agent started from a module role, and a restart never moves between one and a repository's.
7. **A module that cannot be loaded fails closed.** If an enabled module's folder no longer matches its hash (or it ships more than 500 roles, or the records cannot be read), it contributes no roles, `RoleList.errors` says why, and **no project roles are read**: its role names are unknown, and a repository must not take one of them (0132's rule for an unreadable user roles folder). `fleet module update <name>` or `disable` clears it. Built-ins are still offered; they grant nothing.
8. **Restart** resolves the role again, as before, with two more rules, because module roles outrank built-ins and a restart must not swap an agent's program for another package's. It moves **into** a module role only from the same module's. It moves **from** a module role only to that, or to the user's own (a user role or preset). Otherwise, a disabled or removed module included, the agent restarts from its snapshot (0133). A module role's `manages = "project"` is kept only while such a role still grants it, so disabling the module takes the reach away from the next restart (unlike a deleted user role, which keeps it: revoking a package is not the user editing their own file).

## Consequences

- `fleet-node` depends on `fleet-module`, for `package::install::read_installed`.
- Listing roles hashes every enabled module's folder, on the blocking pool, on each request and restart. Nothing caches it yet; a cache keyed by the record can be added if large packages make it show.
- A running agent keeps its reach when its module is disabled, as for a deleted role; stop it to take it away.
- A role's `program` and `env` are not capabilities: installing a module is trusting its roles. Showing them in the approval plan is a later improvement (the GUI sheet, M5.2).
- A module that enabling or adding finds the live registry would leave out (a clashing label prefix) is left disabled, so it contributes no roles. One a later build leaves out still does: roles do not run in the registry.
