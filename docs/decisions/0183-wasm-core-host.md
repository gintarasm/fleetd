# 0183 — The core WIT and the WASM host

**Status:** accepted · 2026-12-02 (M5.1 slice 5, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Builds on:** [0180](0180-modules.md) §1, §5, §7, [0181](0181-module-toml-schema-1.md) (the checked `Package`), [0182](0182-module-install-and-trust.md), [0092](0092-workflow-host-and-run-action.md) (the `Module`/`Host` line and the checked host); the [modules spec](../superpowers/specs/2026-12-02-modules-design.md) §4, §6, §7. **Amends:** 0181 §8 (adds the `message` capability).

## Context

ADR 0180 makes a module's core part a WASM component (`fleet:module/core@1`) that fleetd runs behind the same `Module` and `Host` interface as the built-ins, with a memory cap and per-call timeouts. 0092 shaped `Host` as "the future WIT world's imports". Slice 5 writes that WIT and the wasmtime host; registering installed WASM modules in fleetd needs slice 4's live registry and is a follow-up.

## Decision

1. **The WIT** is `wit/fleet-module-core.wit`: package `fleet:module@1.0.0`, world `core`. It exports one function, `run(call) -> result<outcome, error>`, the `Module::run` of one action; the actions themselves are the manifest's `[[core.actions]]` (0181), not asked of the guest. It imports one interface, `host`, mirroring `Host`: `exec`, `read-file`, `list-dir`, `spawn`, `check-spawn`, `list-agents`, `running-agents`, `set-labels`, `forget`, `settings`, `storage-get`/`-put`/`-delete`/`-keys`, `notify`, `message` and `run-action`. Params, outcomes and views are typed WIT records and variants matching `fleet.proto` (`ParamValue`, `ActionResult`, `View` with diff, table and text), not encoded protobuf, so a guest needs no protobuf library. The world is not frozen until M5.1 ships: slice 9 adds the event and timer exports to it.
2. **No WASI.** The linker defines only `fleet:module/host` (and its types), so a component may import nothing else: no files, clock, randomness, environment or network except through checked host calls. A component importing anything else fails to load, naming the import. Guests are built for `wasm32-unknown-unknown` and made components with `wasm-tools component new` (slice 15's template does the same instead of `wasm32-wasip2`). `net:` stays parsed but not granted; network access (a WASI HTTP allow-list or a host call) is a later decision.
3. **Every host call is a checked one.** The registry validates the call and wraps the host in `Checked` (0092) as for a built-in; the WASM host only translates. The store holds no borrowed host: each guest import sends a job to a loop that runs beside the guest in the call's own future and owns the `&dyn Host`. A refusal reaches the guest as `error.forbidden`, which it may handle; an unhandled one returned from `run` is the call's `forbidden:` error.
4. **New host calls**, each behind a capability checked in `Checked`:
   - `notify(title, body)`: `notify` (0181).
   - `message(agent, text)`: writes to the mailbox of an agent in the caller's scope, like `fleet message`. It needs the new capability **`message`** (the user's answer, 2026-12-02), which 0181 §8's list gains.
   - `run-action(name, params, cwd)`: another module's action as the caller, through `RunAction`, with `action:<module>.<action>` (0181). It starts something new, so after a cancel it stays cancelled, like `spawn`.
   `Host` gets them as default methods that refuse ("this host does not support it yet"); fleetd implements them in the wiring follow-up.
5. **One instance per call.** Each call gets a fresh `Store` and instance, so no guest state outlives a call (durable state goes through `storage-*`), a trap cannot poison the next call, and nothing is resident between calls.
6. **Memory:** each instance's linear memory is capped by wasmtime's `StoreLimits` (default 64 MiB, spec §6); growing past it traps (`trap_on_grow_failure`) and fails that call only, as `module <name>: <action> faulted: it went over its memory cap (…)`.
7. **Timeouts:** a per-call wall-clock deadline (default 10 minutes, a node's default `exec` timeout; `ActionSpec` has no per-action timeout yet). The engine uses epoch interruption: while any call is in flight a thread advances the epoch every 10 ms, and at each tick a running guest yields to the async runtime and traps once past its deadline. So a guest's busy loop never blocks the daemon's runtime thread, and a tokio timeout around the call also ends one waiting in a host call. A timeout fails as `<action> timed out after <d>`. The ticker thread is started on the first call and sleeps while no call runs.
8. **Lazy (spec §7).** The wasmtime `Engine` is made on the first WASM call, not at startup; a module's component is compiled on its own first call, on the blocking pool. A component that does not compile or link fails every call of that module (`module <name>: cannot load <wasm>: …`) until the module is rebuilt (reload). Building a `WasmModule` and listing its actions read nothing but the manifest.
9. **wasmtime** is a dependency of the new `fleet-module-host` crate with default features off (`cranelift`, `runtime`, `component-model`, `async`, `std`). Its cost is binary size once fleetd links the crate (the wiring follow-up), not startup time.
10. **Concurrency (for slice 7):** a module's fifth concurrent call waits for a slot rather than being refused; the wait counts against the call's deadline.
11. **The test component** is `crates/fleet-module-host/tests/fixtures/fixture.wasm`, committed with its source (`guest/`) and `build.sh`, so CI needs no wasm toolchain. The build is reproducible (the same bytes from the same source); after changing the WIT or the guest, rebuild and commit both.
12. A package's `run` actions keep running as manifest-only ones (`ManifestModule`, slice 3) when it also has a `wasm` core; `pane` actions wait for slice 11; every other action is the component's.

## Consequences

- Wiring (a follow-up on slice 4): fleetd builds a `WasmModule` for each enabled installed package with `[core] wasm`, from the bytes it hashed (0182), into the live registry, and implements `notify`, `message` and `run-action` on its host. `fleet module reload` then rebuilds the module, which recompiles it.
- Traps and timeouts are `Failed` errors today; slice 7 counts them as faults for auto-disable.
- Clients and docs that list capabilities gain `message`.
