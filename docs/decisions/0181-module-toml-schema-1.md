# 0181 — `module.toml`, schema 1

**Status:** accepted · 2026-12-02 (M5.1 slice 1, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Amended by:** [0183](0183-wasm-core-host.md) (§8 gains `message`).

**Builds on:** [0180](0180-modules.md) and the [modules spec](../superpowers/specs/2026-12-02-modules-design.md) §3–4. **Extends:** [0092](0092-workflow-host-and-run-action.md)'s capabilities and param kinds.

## Context

ADR 0180 makes a module one package with one `module.toml`. The spec's §3 shows an example but leaves the exact rules open: what is required, how strict the parser is, what a manifest-only action may run, and which capabilities exist before the slices that grant them. Slice 1 is a pure loader in `fleet-module` (`package/`); install, trust and running come later.

## Decision

1. **Header.** `schema = 1`, `name`, `version` and `api = "fleet:module@1"` are required; `description` is optional (empty). `schema` and `api` are checked first, so a newer file is refused for its version ("schema 2 is not supported (supported: 1)"), not for fields schema 1 does not know. `name` is `[a-z0-9-]`, 1–64 bytes (the registry's module id rule); `version` is a non-empty string (no semver rule in schema 1).
2. **Strict.** Unknown keys are errors everywhere schema 1 defines the shape (top level, `[core]`, actions, params, timers, events, settings), so a typo is caught on install. `[ui]` is kept as written and not checked: the UI part is M5.2's, which will tighten it.
3. **Validated form.** The loader produces a `Package` whose core part carries the same `Manifest` (capabilities) and `ActionSpec`s the built-ins produce, with actions checked by the registry's own `check_spec`. Settings are `ParamSpec`s keyed by their table key, in the file's order.
4. **`[core]`** takes `wasm` (a path) or `command` (an argv), not both, or neither (manifest-only). Without code, a `[[core.timers]]` or `[[core.events]]` entry is an error (nothing would handle it), and every action needs `run` or `pane`.
5. **Paths stay in the package.** `wasm`, `roles` entries and a `command` whose `argv[0]` contains `/` must name a file by a relative path: no backslash, and no empty, `.` or `..` component (a leading `./` is fine). A bare `command` program (`python3`) is looked up on `PATH`; it may not be empty, `.` or `..`, and the subprocess host (0184) decides how it is approved. The check is on the text only: a symlink inside the package can still point outside it, so install (0182) or the slice that reads the file must resolve paths against the package root or refuse symlinks.
6. **Actions.** `name` is `<module>.<action>` with the action part `[a-z0-9-]`; repeats are errors. `callers` is `["user"]` (the default) or `["user", "agents"]`. `target` names an `agent` param, as `target_param` does.
7. **Manifest-only actions.** `run = [...]` needs `exec:<argv[0]>` (or `exec:*`); `pane = [...]` also needs `ui:pane`. `argv[0]` is a literal program name. Any element may hold `{param}` placeholders naming a declared param that always has a value (`required` or with a `default`); a value always stays inside its one element (no shell). `{{` and `}}` are literal braces. `argv` and `labels` params may not be placeholders, since they are not one element. A value is not checked further: one starting with `-` in a positional slot is an option to the program (an agent passing `--kubeconfig=…` to `kubectl logs {pod}`), so authors put `--` before positional placeholders where the program takes it, or write options as `--flag={x}` (decided with slice 3; values are not refused). Durations are substituted in the manifest's syntax (`30s`, `1500ms`).
8. **Capabilities.** 0092's set (`exec:`, `fs:read:`, `spawn`, `labels:<prefix>` (at most one), `storage:own`, `stamp:`), plus:
   - `action:<module>.<action>`, `action:<module>.*` and `action:*`;
   - `ui:pane`;
   - `notify`;
   - `net:<host>` (dot-separated labels of letters, digits and inner `-`; a leading `*.` and a `:port` too): **parsed and kept, but not granted** until a slice implements network access. A manifest may declare it now so that install approval (0182) can show it.
   Anything else is an error.
9. **Params** take 0092's kinds plus **`node`** (a new `ParamKind`, `PARAM_NODE = 11`, wire-compatible): a node's name, as a string. A `node` default must name a node the loader is given; until M6 the only node is the controller's own, `local`, and `RunAction` refuses any other. Defaults are checked as a call's value would be (a `choice` among its choices, a `path` absolute, a `duration` as `30s` or milliseconds, an `argv` non-empty, a `labels` map without reserved `fleet.` keys), because `RunAction` fills them in without checking them again. An `agent` param takes no default: a default would skip the caller's scope check. A setting's name is `[a-z0-9-]`, and a setting cannot be an `agent`.
10. **Timers** take `every` (`15s`, `5m`, `2h`, `1d`; at least 1s) or `cron` (five numeric fields: minute, hour, day of month, month, day of week 0–7; `*`, `n`, `a-b`, `/step`, comma lists; plain digits only, no names), not both. Timer names are `[a-z0-9-]` and unique.
11. **Events** name one of the spec's kinds (`agent.spawned`, `agent.state`, `agent.exited`, `agent.labels`, `agent.reported`, `agent.message`, `spawn.pending`, `module.settings`). `selector` is `k=v, …`: each key once, without whitespace, each value non-empty; an empty selector selects every agent.

## Consequences

- Later slices consume a checked `Package`: install (0182) shows its capabilities, slice 3 runs `run` actions using the same placeholder parser (`package::pieces`), slice 9 schedules its timers and events.
- The spec §3 example's trailing `roles = [...]` sits after `[[ui.palette]]`, so TOML reads it as part of that palette entry, not as the package's roles. A real `roles` key goes above the first table; the spec example should be fixed with slice 16's docs.
- Clients that switch on `ParamKind` treat `node` as a string (CLI `fleet action`, GUI forms).
