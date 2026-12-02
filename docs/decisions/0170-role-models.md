# 0170 — Choosing the model at role spawn

**Status:** accepted · 2026-11-30 (issue #277; agreed with the user in the macro-agents grilling, Q21/Q23; umbrella #281)

**Builds on:** [0130](0130-roles-v1.md) (roles), [0131](0131-m4b-roles.md) and [0133](0133-spawning-a-role.md) (spawning a role, the per-program flag table, snapshots and restart). 0170–0179 are reserved for the macro-agents work.

## Context

A role names its program, but not which model that program runs. A supervisor, a task agent and a helper may want different models from the same program. The user asked for the model to be chosen at spawn, from a short list the role allows.

## Decision

### The role key

- **`models = ["opus", "sonnet", …]`**: the models the role may run. **The first is the default.**
- It is a non-empty array of distinct names, at most 16 (`roles::MAX_MODELS`).
- **Each name** is 1–128 characters of `A-Z a-z 0-9 . _ : / @ + -` and does not start with `-`.
  - It is ASCII only, so a bidi or zero-width character cannot make an approval card or `fleet role show` display a different name than the one that runs.
  - It is never read as an option.
  - claude's `opus[1m]` is outside that set; it can still go in `program`, for a role without `models`.
- A project role may set it too, because a model grants no power.
- **A role whose `program` already sets the model** (`claude --model x`, `--model=x`, codex `-m x` or `-mx`) and also lists `models` fails to load (`program already sets a model (--model); with models, fleetd passes it`). Two model flags would leave it to the program to pick one.
- A role with `models` whose program fleetd has no model flag for **fails to load** (`models needs a program whose model flag fleetd knows (claude, codex, omp), not sh`). The issue says such a spawn is refused. Making it a load error says so in `fleet role list` before anyone tries, and the spawn is refused all the same.
- **A role without `models`** takes no model and runs exactly as before.
- `SaveRole` writes the key after `program`. `RoleSpec.models` (15) carries it.

### The spawn

- **`SpawnRole.model`** (15, the next free number) and `fleet spawn --role R --model M` (`--model` needs `--role`). An explicitly empty `--model ""` is a usage error (exit 2). It never silently means the default. On the wire, empty means "not given".
- **The model is chosen this way:**
  - the asked model, which must be in the role's list (`role coder has no model "haiku" (its models: opus, sonnet)`; the asked name is quoted with its escapes and cut to 128 bytes);
  - without one, the role's first;
  - a role without `models` refuses any model (`role plain takes no model (it lists no models)`).
- Agents use the same request, within their usual spawn scope (`spawnable_by`, quotas, approval). There is no extra rule.
- **The flag table** (`roles::model_flag`), by the program's base name, as the instructions table is:

  | Program | Flag |
  |---|---|
  | claude | `--model <m>` |
  | codex | `-m <m>` |
  | omp | `--model <m>` |

  The flag goes after the role's own arguments and before the instruction flags and the prompt: `claude --continue --model opus --append-system-prompt … -- task`. If a program not in the table is somehow given a model, the build refuses it (`fleetd does not know how sh takes a model`).
- **How the flags were checked: only claude's was run.**
  - **claude 2.1.332** is installed here. Its `--help` lists `--model <model>`.
  - **codex `-m` was not run against an installed binary.** It is taken from codex's documented `-m, --model <MODEL>`, as the issue gives it. codex is not installed on this Mac.
  - **omp `--model` was not run against an installed binary either.** It was read from the source of omp 19.4.0 (`@oh-my-pi/pi-coding-agent`), fetched with `npm pack` into a scratch folder:
    - `src/cli/flag-tables.ts` lists `"--model": "model"` among the plain string flags;
    - `parseArgs` (`src/cli/args.ts`) gives a known string flag the next token as is;
    - there is no `-m`;
    - `--model` is not one of the flags whose value is joined from several tokens as a Windows path.

    The package could not be executed in this run: it needs bun ≥ 1.4.4, and a full run needs a model account.
  - **To verify them later:**
    - **codex:** install `@openai/codex` into a scratch npm prefix. Spawn a role whose `program` is a wrapper script that runs `codex debug prompt-input "$@"`, and check that the chosen model is the one reported. This is how ADR 0133 checked `developer_instructions`.
    - **omp:** with bun ≥ 1.4.4, run omp's own `parseArgs` on the argv fleetd builds, for example `["--model", "m", "--append-system-prompt", "x\n", "--", "go"]`, and check that `model` is `m` and `messages` is `["go"]`. This is how ADR 0133 checked 19.3.0.

### The snapshot, restart, duplicate, approval and show

- **`RoleSnapshot.model`** (8) is the model the agent runs: the asked one, else the default. It is empty when the role has no `models`.
- **Restart** keeps the snapshot's model even when the role's default has changed since.
  - **The role no longer lists the model** (the user's decision, 2026-11-30): the restart uses the role's **current default**, its first model. Everything else is rebuilt from the current definition as usual. `Restarted.note` says so: `sonnet is no longer in role "coder"'s models; restarted on haiku`. The new snapshot records the new model. The other fallback rules (0133) are unchanged.
  - **The role no longer has `models` at all:** there is no default to switch to, so the agent restarts **from its snapshot**, with its old argv and model, and the note says why (`role "coder" no longer offers model sonnet (it lists no models)`).
  - **The snapshot has no model and the role now has `models`:** the restart uses the role's default, as a new spawn would. A role with `models` always runs one of them.
- **Duplicate in the GUI does not keep the model yet.** The snapshot carries it, but fleet-gui's Duplicate builds its `SpawnRole` without `model`, so the duplicate runs the role's default.
- **Save as role in the GUI can keep `models` for a program without a model flag.** It copies the base spec's `models` while the user may change the command. The daemon's `SaveRole` check then refuses the role, or a hand-edited result fails to load.
- **Both are tracked in #280,** with the GUI model picker. fleet-gui is not changed here, except one test line. (Done since: [0177](0177-gui-model-picker.md).)
- **Approval:** `PendingSpawn.model` (10) is set wherever `PendingSpawn.role` is: the direct role spawn and the worktree host. `fleet pending` prints `role coder, model opus` and its JSON gains `role` and `model`. The argv on the card already contains the flag.
  - **No new re-check:** the check after approval compares args, so a role whose model list changed while the spawn waited, and so builds a different argv, is refused as before.
- **`fleet role show <name>`** prints `models: opus (default), sonnet`. **`fleet role show --agent`** prints `model: sonnet`. The JSON has `spec.models` and `snapshot.model`. `changed_since` compares the whole `RoleInfo`, so an edit to `models` counts as a change.

## Consequences

- The proto gains `RoleSpec.models` (15), `RoleSnapshot.model` (8), `SpawnRole.model` (15) and `PendingSpawn.model` (10). They are additive. An older daemon ignores `SpawnRole.model`, and fails to load a role with `models` because unknown keys are errors, so it never runs the wrong model without saying so.
- **fleet-gui** changes by one line: its test builds `RoleSnapshot` with every field. The model picker is a follow-up.
- Perf not measured (`PERF_CI` off). Nothing new runs at idle. A role spawn does one more list lookup.
