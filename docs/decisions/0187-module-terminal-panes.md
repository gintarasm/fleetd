# 0187 — Module terminal panes

**Status:** accepted · 2026-12-02 (M5.1 slice 11, issue [#296](https://github.com/gintarasm/fleetd/issues/296), umbrella [#299](https://github.com/gintarasm/fleetd/issues/299))

**Builds on:** [0180](0180-modules.md) §1 and §3 (core parts contribute terminal panes), [0181](0181-module-toml-schema-1.md) §7 (`pane = [...]` needs `ui:pane` and `exec:<argv[0]>`); the [modules spec](../superpowers/specs/2026-12-02-modules-design.md) §4–5 ("terminal panes are not agents").

## Context

A module's manifest-only `pane = [...]` action (a `kubectl exec -it {pod} -- sh`) opens a terminal running its argv. The spec says the PTY lives in fleetd like every terminal, is tied to the pane's lifetime, never appears in `fleet ls`, the graph or quotas, and cannot be messaged by agents. The GUI's pane slot is M5.2; M5.1 needs the daemon side, a request to open one, and a way to attach to it from the CLI for tests. Agents' PTY, input and render paths are the hot paths fleetd is measured on; panes must not add work to them.

## Decision

1. **A pane is not an agent.** It has no row in the node store: no id from the agent sequence, no history, scrollback, snapshot, mailbox, labels, report or quota count. `ListAgents`, the graph, `fleet wait` and every agent-addressed request ignore it by construction (they read the node, which never hears of it).
2. **Its own PTY host.** Panes run on a `PtyHost` of their own (the same reader and input code as agents), made on the first `OpenPane`. With no pane ever opened it does not exist; it shares no lock, map or thread with the agents' host, and nothing on the agents' paths checks for panes. A daemon stop and a restart's exec SIGKILL every pane and reap it with `waitpid` themselves (a reader may be stuck handing output to a client that stopped reading), as they do for `Exec` children (ADR 0091), so none outlives the daemon or becomes a zombie of the exec'd one.
3. **Owned by one connection.** `OpenPane { name, params, cwd, cols, rows }` (requests 135–138, response and events 135–136) validates the action's params exactly as `RunAction` does (the registry, the caller's host), checks the argv against `ui:pane` and `exec:<argv[0]>` again (the loader already did, 0181 §7), and starts the argv (never a shell) in the call's cwd with the node's login env and `TERM=xterm-256color`. It answers `PaneOpened { pane_id, title, argv }` before any output. Pane ids are the daemon's own sequence, unrelated to agent ids. Output streams raw, in order, to that connection only, as `PaneOutput` events; the client runs its own terminal emulator (no snapshot: the opener sees the pane from its first byte). `PaneInput`, `PaneResize` and `ClosePane` name a pane of the same connection; another connection's pane is "no open pane". `PaneClosed { exit_code }` is a pane's last event.
4. **Killed with its client.** Closing the connection (or `ClosePane`) sends SIGHUP then SIGTERM to the pane's process group, and SIGKILL 2 s later if it is still running. There is no detach and no re-attach: a pane lives exactly as long as the view that opened it. A descendant that leaves the group (`setsid`) and keeps the terminal open is out of reach, as for agents; fleetd logs that it gave up on the pane.
5. **The user's only.** Panes are UI. Every pane request from an agent is refused `forbidden:` (exit 3), whatever the action's `callers` say; `ListActions` lists pane actions in a separate `panes` field, empty for agents, so `fleet action ls` and old clients see no change and `RunAction` never runs a pane action.
6. **Limits.** At most 8 panes per connection. Each pane's output queue is bounded (64 chunks): a client that stops reading stalls only its own panes. A pane's input goes through its own queue (64 chunks) to a writer thread of its own, so a pane that does not read its input never blocks the connection (which must still see `ClosePane` and its own end); when the queue is full, `PaneInput` is refused. Like agent input, it is not a request in flight (it never holds off a restart).
7. **CLI.** `fleet pane` lists the pane actions; `fleet pane <module>.<action> [key=value]...` opens one and attaches this terminal (raw mode, resizes followed) until it exits (`fleet` exits with its code) or Ctrl-\ closes it. The end of stdin does not close it.

## Consequences

- Module code (WASM, subprocess) gets panes through the same `Module::panes` and `Module::pane` the manifest-only module implements; nothing in the server is manifest-specific.
- `OpenPane` reads slice 4's live registry, like `RunAction`, so an enabled installed module's panes open; a call keeps the build it started on.
- M5.2's GUI pane slot sends `OpenPane` on its own connection and renders `PaneOutput` in a terminal view; closing the tab closes the pane.
- A pane that must survive its view (a long `kubectl port-forward`) is an agent or a `run` action, not a pane; if one is wanted later it is a new decision.
