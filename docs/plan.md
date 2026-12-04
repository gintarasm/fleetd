# fleetd — Plan

Status: agreed design, pre-implementation (2026-11-13). Decisions are recorded in [`decisions/`](decisions/).

## Vision

A fast, reliable agent fleet manager — in the same space as [Orca](https://github.com/stablyai/orca) — written in Rust.

- **Start:** orchestrate existing CLI coding agents (Claude Code, Codex, Gemini CLI, …) running locally and on remote machines.
- **End goal:** also host a built-in agent runtime, plugged in as a native adapter ([0015](decisions/0015-scope-positioning-roadmap.md)).

**Positioning:** a small, opinionated core done extremely well, extensible through modules, leaning server/headless-first. We win on exactly where Orca hurts: daemon that survives UI crashes, no lag with many agents, solid remote connectivity, no leaked daemons.

**User:** a single developer (the author). Data model and protocol must not preclude multi-user later.

## Performance budget (hard, CI-enforced)

| Metric | Budget |
|---|---|
| Cold start (GUI to usable) | < 200 ms |
| Concurrent agents per node without UI lag | ≥ 50 |
| Input-to-render latency | < 16 ms |
| Daemon idle RSS | < 50 MB |

Any regression fails CI and requires explicit approval by the user. See [0014](decisions/0014-performance-gate.md) and [`perf-log.md`](perf-log.md).

## Architecture

```
            macOS laptop                                   Linux box(es)
 ┌──────────────────────────────────────┐          ┌──────────────────────────┐
 │ fleet-gui (gpui, menu-bar resident)  │          │ fleetd (role: node)      │
 │        │ unix socket (protobuf)      │          │  PTYs · terminal grids   │
 │ fleetd (roles: controller + node)    │──SSH────▶│  worktrees · SQLite      │
 │  controller: fleet view, modules,    │  stdio   │  adapter plugins (wasm)  │
 │   secrets (Keychain), node bootstrap │          │  systemd --user, lingering│
 │  node: local PTYs, worktrees, SQLite │          └──────────────────────────┘
 └──────────────────────────────────────┘
```

- **One binary, two roles.** `fleetd` runs as `node` (owns agent processes, PTYs, terminal state, SQLite) and/or `controller` (aggregates nodes, runs modules, holds secrets). The Mac runs both in one process; remote boxes run node only. Nodes are autonomous: agents keep running if the laptop sleeps or the GUI crashes. ([0002](decisions/0002-daemon-and-gpui-client.md), [0003](decisions/0003-node-controller-roles.md))
- **Transport:** controller → node over SSH (`ssh host fleetd --stdio` / forwarded socket). No open ports, no relay. TLS/QUIC listener later. ([0004](decisions/0004-ssh-transport.md))
- **Protocol:** protobuf (prost) messages, length-framed over any byte stream, custom light RPC, dedicated binary frames for terminal output, version handshake. Same protocol GUI↔daemon and controller↔node. ([0006](decisions/0006-wire-protocol.md))
- **Terminal state:** each node keeps a headless `alacritty_terminal` grid + bounded on-disk scrollback per agent. Reattach = instant snapshot + live stream. ([0005](decisions/0005-terminal-state-on-node.md))
- **Modules** (were plugins): one package with a core part in fleetd and a UI part in fleet-gui; WASM components (wasmtime + WIT), a subprocess escape hatch for core parts, or manifest-only; no native code loaded into fleetd or the GUI (a subprocess is a program of its own). UI is rich native views, a sandboxed canvas and terminal panes. ([0007](decisions/0007-plugin-system.md), [0180](decisions/0180-modules.md))
- **Status detection:** agent CLI hooks first, PTY heuristics fallback; status carries source + confidence. ([0008](decisions/0008-agent-status-detection.md))
- **Control-plane direction:** the controller as a control plane that runs on any host, an MCP channel per agent for messaging and spawning, and credentials split into a core broker plus secret-provider plugins ([0019](decisions/0019-control-plane-direction.md)).

## Domain model ([0025](decisions/0025-core-knows-agents-workflows-own-hierarchy.md), supersedes 0009)

- **The core knows nodes and agents only.** An agent is a process on a node with a cwd, env, terminal and history.
- **Labels:** agents carry opaque key/value labels (`project=fleetd`, `git.worktree=…`). The core stores and filters them without interpreting them. Only user clients and modules write them; agents cannot.
- **Modules** (workflows before [0180](decisions/0180-modules.md)): projects, workspaces, worktrees and tasks are higher-level concepts owned by the core parts of **modules**.
  - Each module exposes named actions that any interface (CLI, GUI, iOS, web) calls with `RunAction`.
  - They are built on generic node primitives (`Exec`, `ReadFile`, `ListDir`) and labels.
- **The built-in git-worktree module** owns worktree-per-agent, the read-only diff, archive, clone and fetch-back.

## Storage ([0010](decisions/0010-storage-and-layout.md))

- Worktrees: `~/.fleet/worktrees/<repo>/<slug>`, branch `fleet/<slug>`.
- State: SQLite (WAL) per node. Scrollback: on-disk ring buffers per agent. History: rendered lines, an in-memory tail plus on-disk segments per agent ([0021](decisions/0021-agent-history.md)).
- Archive cleanup refuses when dirty/unpushed unless forced.

## Remote nodes ([0011](decisions/0011-remote-nodes.md))

- `fleet node add user@host`: detect OS/arch, upload static (musl) `fleetd` to `~/.fleet/bin`, run as `systemd --user` with lingering, auto-upgrade on version mismatch. No root.
- Workspaces on a node: point at an existing directory, or clone (from origin via ssh-agent forwarding; git bundle over SSH as fallback).
- Results: local repo fetches the task branch from the node over SSH — no need to push WIP to the forge.

## Credentials ([0012](decisions/0012-credentials.md))

- Secrets live in macOS Keychain on the controller, granted per node / project / workspace / task.
- Injected at agent spawn as env vars or tmpfs files (0600), deleted on exit; never logged; masked in scrollback.
- Browser/OAuth flows on nodes (MCP OAuth, `claude login`): controller opens the URL on the Mac and sets up an SSH reverse port-forward for the localhost callback.
- ssh-agent forwarding: opt-in per node.

## Modules ([0180](decisions/0180-modules.md), amends [0007](decisions/0007-plugin-system.md); [spec](superpowers/specs/2026-12-02-modules-design.md))

A **module** is one package (`~/.fleet/modules/<name>/module.toml`, one approval) with up to two parts:

| Part | Runs in | Contributes |
|---|---|---|
| Core | fleetd on the controller (WASM, subprocess or manifest-only) | actions (also MCP tools for agents), observe-only events, timers, settings, roles, terminal panes, storage |
| UI | fleet-gui's own wasmtime (WASM or manifest-only) | rich native views, canvas, slots, keys, palette, link handlers, themes, sidebar grouping |

git-worktree and projects are built-in modules. Capabilities are declared per part, approved at install, re-approved on new ones; only the user manages modules. Agent adapters (M5c) and node providers ([0026](decisions/0026-node-providers-and-transports.md), M6) join the package format in their own milestones.

## v1 scope

**In:** spawn/manage CLI agents in PTYs · agent labels + modules (built-in git-worktree) · live terminal + fleet sidebar (grouped by label, status badge, last line) · up to 4 splits · command palette · status detection · native notifications via menu-bar app · read-only diff view · local + remote nodes · modules (core and UI parts) · credential forwarding.

**Later:** chat UI · diff line comments → agent · agent roles are now on the roadmap (M4b, M4c, M5b, M7b; [0130](decisions/0130-roles-v1.md), [0035](decisions/0035-agent-roles.md)) · built-in browser / computer use · mobile apps · scheduled automations (now module timers, M5) · usage/account tracking · integrations · TLS/QUIC transport · agents surviving a fleetd crash (holder process per agent, [0032](decisions/0032-daemon-restart-handoff.md)) · non-git snapshot diffs · built-in agent runtime · multi-user.

**Platforms:** controller + GUI on macOS; nodes on Linux (and macOS). Windows deferred.

## Crate layout ([0016](decisions/0016-crate-layout.md))

| Crate | Purpose |
|---|---|
| `fleet-proto` | protobuf messages + framing |
| `fleet-term` | terminal wrapper (alacritty grid, snapshot, history capture and rendering) shared by node, CLI and GUI ([0023](decisions/0023-crates-term-client.md)) |
| `fleet-node` | PTYs, terminal grid, history, worktrees, SQLite |
| `fleet-client` | blocking, transport-generic protocol client (unix socket, any stdio command) ([0023](decisions/0023-crates-term-client.md)) |
| `fleet-controller` | fleet view, SSH transport, bootstrap, secrets |
| `fleet-module` | module manifest, capabilities, params, `Module`/`Host` traits, registry (was `fleet-workflow`) |
| `fleet-module-host` | wasmtime and subprocess hosts for core parts, over the WIT worlds in `wit/` (the UI host will live in `fleet-gui`) |
| `fleet-module-sdk` | Rust SDK for a module's WASM core part (guest side; template in `templates/module-core/`) |
| `fleetd` | daemon binary wiring roles |
| `fleet-gui` | gpui client (macOS shell over a platform-neutral core) ([0028](decisions/0028-gui-client.md)) |
| `fleet-cli` | thin scripting client |
| `fleet-perf` | benchmarks and the performance gate ([0014](decisions/0014-performance-gate.md)) |

## Milestones

| | Milestone |
|---|---|
| **M0** | Workspace skeleton, benchmark harness (50 fake agents flooding PTYs), CI perf gate, baselines |
| **M1** | Local node: PTYs, terminal grid, scrollback, SQLite, protocol, `fleet-cli` — done 2026-11-13 ([0018](decisions/0018-m1-protocol-and-node.md)); new benchmarks' baselines are recorded from CI |
| **M2a** | Daemon side of the GUI: agent history (tail + pages), protocol v2 (history, spawn-attach, lag and activity events, primary client, labels), the 50-agent flood fix, `fleet-term` and `fleet-client`, CLI `history`/`screen`/`label`, `fleetd --stdio`, login-shell env, the fleet agent skill — done 2026-11-13 ([0021](decisions/0021-agent-history.md), [0022](decisions/0022-protocol-v2.md), [0023](decisions/0023-crates-term-client.md), [0024](decisions/0024-agent-skill-stdio-env.md)); new benchmarks' baselines are recorded from CI |
| **M2b** | gpui client: sidebar, terminal pane with history, splits, menu-bar app, connect sheet, GUI benchmarks — done 2026-11-14 ([0028](decisions/0028-gui-client.md)); `fleetd.app` via `scripts/bundle-macos.sh`; GUI baselines are recorded from CI. Follow-ups: command palette, diff view (M3), light-theme polish, Intel/Linux GUI |
| **M2c** | Daily-drive polish: native-feeling UI polish of fleet-gui (unified translucent titlebar with inline traffic lights, blur, SF typography and spacing, native context menus, scrolling and motion; starts with a time-boxed gpui restyle spike compared side by side with the user's reference before deciding gpui vs a native app), plus agent lifecycle: Restart an exited agent (same program/args/cwd/labels, new id) and Remove/forget exited or lost agents (a node request that drops the list entry and its history), per tab and bulk "Clear exited", GUI and CLI; restart fleetd into a new build with agents kept running (`fleet daemon restart`, GUI Restart fleetd, `scripts/install.sh`; [0032](decisions/0032-daemon-restart-handoff.md)) |
| **M2d** | GUI polish: New terminal (⌘T, a login shell labelled `kind=shell`; [0038](decisions/0038-gui-new-terminal.md)); a summary bar in a pane whose agent ended (exit code, run time from the node's new exit time, Restart, Copy last output, Remove; [0058](decisions/0058-ended-pane-summary.md)); motion and feedback: panes ease in, focus-ring cross-fade, focus mode, copy feedback, exit toasts with Restart, optional celebration ([0065](decisions/0065-gui-motion-and-feedback.md)); workspace tabs, a split layout each, saved per target (⌘⌥T, ⌘⌥W, ⌘⇧] / ⌘⇧[, ⌘⌥1…9; [0061](decisions/0061-gui-workspace-tabs.md)) |
| **M3** | Satellite: agents spawning agents ([0033](decisions/0033-satellite-milestone.md)): per-agent token and `fleet.parent`, the agent channel through the token-authenticated `fleet` CLI (spawn, inspect and stop descendants, `fleet report`; no MCP server, [0034](decisions/0034-agent-communication.md)), spawn quotas, `fleet tree`, and a full-window graph view of everything running (tidy tree per machine and project, status dots, subtree stop/remove, keyboard first); agent communication: `fleet wait`, automatic exit reports, a mailbox with verified senders, leases for shared resources, broadcast, and questions answered in the GUI — done 2026-11-17 ([0072](decisions/0072-agent-identity-by-session.md), [0073](decisions/0073-graph-view.md), [0074](decisions/0074-sidebar-tree-and-fleet-tree.md), [0075](decisions/0075-fleet-report-and-inferred-status.md), [0076](decisions/0076-mailbox-exit-reports-wait.md), [0077](decisions/0077-leases.md), [0078](decisions/0078-questions.md), [0079](decisions/0079-spawn-approval.md), [0088](decisions/0088-inferred-waiting-sweep.md), [0089](decisions/0089-graph-message-lines.md)); spawn approval (`[node] spawn_approval`) and inferred `waiting` added. The graph benchmarks and the `perf-wall` lease wait for the user's `Perf-Approved` change (#118, #124); perf not yet measured (PERF_CI off) |
| **M4** | Workflows ([0090](decisions/0090-m4-workflows.md)): node primitives (`Exec`/`ReadFile`/`ListDir`, `fleet node exec/cat/ls`; [0091](decisions/0091-node-primitives.md)), the `RunAction` interface and workflow host (`fleet action ls/run`; [0092](decisions/0092-workflow-host-and-run-action.md)), the built-in git-worktree workflow (`fleet wt new/ls/diff/archive/prune`, `[workflows.git-worktree]`; [0093](decisions/0093-git-worktree-workflow.md)), the GUI diff pane, New worktree and Run Action… ([0094](decisions/0094-gui-diff-view-and-actions.md)), and the agent skill's worktree section — done 2026-11-23 (PRs #177, #179, #183, #186, and the skill/README/plan PR; [0025](decisions/0025-core-knows-agents-workflows-own-hierarchy.md); core labels landed in M2a). The new benchmarks (`exec_true_roundtrip_ns`, `diff_view_build_10k_lines_instructions`, `gui_diff_open_ns`, `gui_diff_scroll_frame_ns`) wait for the user to record baselines; perf not yet measured (PERF_CI off) |
| **M4b** | Roles ([0130](decisions/0130-roles-v1.md)): reusable agent templates as TOML files (`~/.fleet/roles/`, `<repo>/.fleet/roles/`; user wins), with program, instructions, cwd, worktree, labels, env, name pattern and spawn-time `vars`; no inheritance; the daemon resolves them; `fleet spawn --role` from the CLI, agents and the GUI; `fleet.role` label; instructions passed per program; `fleet role list/show`; scoping: `spawnable_by` and `manages = "descendants" \| "fleet"` (the overseer); presets (0084) become roles; Settings › Roles list and Save as role — done 2026-11-29 (PRs #195, #202, #203, #204, #205, and the skill/README/plan PR; [0131](decisions/0131-m4b-roles.md), [0132](decisions/0132-role-files-and-loader.md), [0133](decisions/0133-spawning-a-role.md), [0134](decisions/0134-m4b-fleet-scope.md), [0135](decisions/0135-m4b-gui-roles.md), [0136](decisions/0136-an-agent-reads-its-own-role.md)); perf not measured (PERF_CI off) |
| **Projects** | Projects as a workflow ([spec](superpowers/specs/2026-11-29-projects-design.md)): a name and folders in the built-in `projects` workflow; membership by the `project` label (stamped on the user's spawns, by the daemon before the agent starts since [0144](decisions/0144-daemon-stamps-project-at-spawn.md), inherited), else folder, else the repository's main checkout; the `Data` action outcome and `GitInfo.main_checkout`; `fleet project ls/new/edit/rm` and `fleet ls/tree --project`; `manages = "project"` overseers; in the GUI a picker (⌘⌥P) with per-project tabs and All, badges, notifications that switch project, and Settings › Projects — done 2026-11-30 (PRs #207, #213, #214, #215, #221; [0140](decisions/0140-projects-workflow.md), [0141](decisions/0141-action-data-outcome.md), [0142](decisions/0142-project-scoped-overseer.md), [0143](decisions/0143-gui-projects.md)); perf not measured (PERF_CI off) |
| **M4c** | Role editor in the GUI: create, duplicate, edit (instructions included) and delete roles, saved as user or project roles through `SaveRole`/`DeleteRole` ([0130](decisions/0130-roles-v1.md) §5) |
| **M5** | Modules ([0180](decisions/0180-modules.md), [spec](superpowers/specs/2026-12-02-modules-design.md)): **M5.1** core host (renames, manifest, `fleet module` installer, capabilities, WASM and subprocess hosts, actions, events, timers, settings, roles, panes, live reload, built-ins ported, MCP exposure), with a gpui canvas spike alongside (M5.1 merged except its benchmarks and the WASM and subprocess event handler; perf not measured, PERF_CI off); **M5.2** UI host (wasmtime in fleet-gui, view vocabulary, slots, keys, themes, core↔UI channel, canvas); **M5.3** proof modules (GitHub PRs, the macro-agents set, then Kubernetes) |
| **M5c** | Claude Code + Codex adapters, hook-based status, notifications |
| **M5b** | Role supervision ([0035](decisions/0035-agent-roles.md) §3): restart policy with backoff, context rotation with a handoff note, heartbeat |
| **M6** | Remote nodes via node providers ([0026](decisions/0026-node-providers-and-transports.md)): `node-provider` world, built-in SSH-host provider, SSH/command transports, bootstrap (systemd optional), keepalive and `on_idle`, history archive before teardown; workspace clone and fetch-back as git-worktree actions |
| **M7** | Secrets, OAuth reverse-forwarding, ssh-agent forwarding |
| **M7b** | Role scoping and queues ([0035](decisions/0035-agent-roles.md) §2, §4): grants per role, allowed `fleet` commands, `may_spawn`, tool rules written into the agent program's settings, pluggable queue backends and the dispatcher |

## Licensing

Private for now; revisit before the module API stabilises.
