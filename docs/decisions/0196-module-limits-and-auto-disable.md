# 0196 — Module call limits and auto-disable

**Status:** accepted · 2026-12-03 (M5.1 slice 7, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Builds on:** [0180](0180-modules.md) §5 (at most 4 concurrent calls, auto-disable after 5 faults in 10 minutes), [0183](0183-wasm-core-host.md) §7, §10, [0184](0184-subprocess-core-host.md) §6, §7, [0189](0189-wasm-modules-in-fleetd.md) §2 (notifications are mailbox messages); the [modules spec](../superpowers/specs/2026-12-02-modules-design.md) §6. **Amends:** 0183 §10 (the slot wait no longer counts against the call's deadline).

## Context

0183 and 0184 made traps, crashed or misbehaving processes, the memory cap and timeouts fail the call, as plain `Failed` errors, and left counting them, and the per-module concurrency limit, to slice 7. 0183 §10 decided that a fifth concurrent call waits rather than being refused.

## Decision

1. **A fault is its own error kind.** `ActionError::Fault` is a trap, a process that died, sent a malformed line, flooded a call or went over its cap, a reply that is not an outcome, or a call past its deadline, from either host. It reads like `Failed` to clients. A module's own error (`failed`, `invalid`, `forbidden`), a component that does not compile, a process that cannot start, a forged `spawned` outcome and a call that ran out of time waiting for a slot (3) are not faults. A fault that reaches a caller through `run-action` is a plain failure to the caller: it counts once, for the module that faulted. A subprocess that dies or is stopped with several calls on it is **one** fault: the first call to see it gets it, the others fail plainly (otherwise one crash under 4 concurrent calls would be 4 of the 5).
2. **Counting.** The registry records each fault of each module in one `Faults` that the daemon keeps across registry builds (a reload does not forgive faults). It reads the time from an injectable `Clock`. A fault older than 10 minutes is forgotten. The fifth within 10 minutes **auto-disables** an installed module. A built-in's faults are counted but never disable it (it has no package to fix, 0180 §6).
3. **Concurrency.** A WASM or subprocess module runs at most `Limits::max_calls` calls at once (4). Another call waits for a slot, for at most its call timeout; one that gets none by then fails, saying it waited for a slot, and is not a fault. **Its deadline starts once it has a slot** (amending 0183 §10, where the wait counted against it): otherwise a call that got its slot late would time out almost at once, as a fault, and a subprocess's timeout stops the process under the calls that held the slots. So a timeout always means the module's code ran its full time; a caller may wait up to twice the timeout. The slots are the module instance's, so a registry build has its own; a module's manifest-only `run` actions in the same package take a slot too. Built-ins and manifest-only packages are not limited: their calls are native code or `exec`s under the node's own limits, and a built-in like git-worktree must not hold a fifth spawn behind four waiting for approval. A module that calls its own actions through `run-action` more than 4 deep waits for a slot its callers hold, until the innermost call's deadline: depth is bounded by the deadline, not a deadlock.
4. **Disabling.** Once a module is auto-disabled, the registry refuses its calls at once, naming why: `module <name> was disabled after 5 faults or timeouts within 10 minutes (the last: <error>); `fleet module enable <name>` turns it back on`. It does so both in builds that still hold the module and in the next ones, which leave it out. Off the call's path, fleetd then disables its record (as `fleet module disable` would, so it stays off across restarts), replaces the registry, and writes the same text, prefixed `[<name>]`, to the **user's mailbox**: the notification channel 0189 §2 chose. `fleet module ls` shows the reason as the module's problem while the daemon runs.
5. **Re-enabling.** `fleet module enable`, `update`, `add` and `rm` forget the module's faults and its auto-disable. After a daemon restart the reason is gone (it is held in memory), and the module is simply disabled.

## Consequences

- When module A calls B through `run-action` and B hangs, A's deadline (which started first) ends the call: the timeout is A's fault, and B's is never recorded. Blaming B would need the nested call cut short before A's deadline; left for later.

- Event handler faults (ADR 0185) are not counted yet: no host runs a handler today (the WASM `handle` export is pending). Counting them is the slice that adds it.
- Limits are fixed (4 calls, 5 faults in 10 minutes). Per-module overrides from settings are left for later.
- The GUI's one-click re-enable (spec §6) is M5.2. The mailbox message names the CLI command meanwhile.
