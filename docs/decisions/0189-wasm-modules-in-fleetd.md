# 0189 — WASM modules in fleetd: loading, notify, message and run-action

**Status:** accepted · 2026-12-03 (M5.1 slice 5 wiring, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Builds on:** [0183](0183-wasm-core-host.md) (the WASM host; its Consequences name this follow-up), [0182](0182-module-install-and-trust.md) §6 (an installed folder must hash to its record), slice 4's live registry, [0034](0034-agent-communication.md) (mailboxes).

## Context

0183 built `WasmModule` and left two things to fleetd: putting installed WASM packages into the live registry, and the daemon's side of the three host calls it added (`notify`, `message`, `run-action`), which `Host` refused by default.

## Decision

1. **Loading.** Each build of the live registry makes a `WasmModule` for every enabled installed package whose `[core]` names `wasm`, with the default limits (64 MiB, 10 minutes); any other package stays a `ManifestModule`. The component's bytes are the ones read while hashing the folder against its record (`install::load_installed_code`), not a second read after the check, and the package (its capabilities, actions, settings) is parsed from `module.toml`'s bytes read in that same pass, so what runs, and with what rights, is what the user approved. A file the manifest names must be spelled exactly as it is in the package (checked at install), since a case-insensitive file system would otherwise accept a name the load cannot match. Building it compiles nothing and starts no engine (0183 §8): enabling, listing and reloading cost a hash of the folder, as for any module. `enable`, `disable`, `update` and `reload` replace the build, so a new build has new instances and recompiles on its first call (a `config.toml` save that replaces the build, while a loaded module declares settings, does too); calls in flight finish on the old one. Each build holds every enabled component's bytes; a size cap on components is left for later.
2. **`notify(title, body)`** writes to the **user's mailbox**, from the caller (as `fleet message user` would), with the body `[<module>] <title>` and `body` on the next line. fleetd has no other notification channel yet; when the GUI gets one (spec §6's fault notification), it can show these mailbox messages or `notify` can move to it.
3. **`message(agent, text)`** is `fleet message <agent>` as the caller: the node's own scope rule (the user reaches every agent; an agent its reach, its parent and the user), on top of `Checked`'s check against `list-agents`.
4. **`run-action(name, params, cwd)`** runs the action as the same caller, on the same registry build and cancel flag as the call that made it, through the same validation and checked host as a `RunAction`. It takes no connection or daemon slot of its own (its caller holds one; waiting for another could deadlock). Calls nest at most **8** deep: each level is a module instance of its own (up to 64 MiB for a WASM one), so a module calling its own actions must not grow without bound before slice 7's per-module slots exist. The ninth level fails with `<action>: run-action nested more than 8 deep`.

## Consequences

- `fleetd` links wasmtime through `fleet-module-host`: a larger binary, no startup cost (no engine until a WASM call).
- A module's notifications reach the user through `fleet inbox` (and the GUI's mailbox) until a notification surface exists.
- Per-module limits from settings, fault counting and auto-disable stay slice 7's.
