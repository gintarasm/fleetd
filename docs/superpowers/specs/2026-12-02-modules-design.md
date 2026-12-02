# Modules — design

**Status:** agreed with the user, 2026-12-02 (design grilling, 49 questions). Decision record: [ADR 0180](../../decisions/0180-modules.md). Umbrella: [#299](https://github.com/gintarasm/fleetd/issues/299) (spike #295, M5.1 #296, M5.2 #297, M5.3 #298).

**Builds on:** [0007](../../decisions/0007-plugin-system.md) (plugins), [0025](../../decisions/0025-core-knows-agents-workflows-own-hierarchy.md) (workflows own the hierarchy), [0090](../../decisions/0090-m4-workflows.md) / [0092](../../decisions/0092-workflow-host-and-run-action.md) (workflow host, actions, views, storage), [0132](../../decisions/0132-role-files-and-loader.md) (role files).

## Goal

Make fleetd tunable to how its user works, like [herdr](https://herdr.dev/docs/preview/plugins/)'s plugins: one installable unit adds actions, reactions to fleet events, keys, palette entries, panes and native UI. It must be rich enough for a Kubernetes integration with "game-like" UI, sandboxed so a module can never crash or take over the daemon or GUI, and free when unused.

## 1. Concepts

| Term | Meaning |
|---|---|
| **Module** | One package: `module.toml` plus optional `core.wasm`/subprocess, `ui.wasm`, role files and assets. One approval. Replaces "plugin" and "workflow". |
| **Core part** | Runs in fleetd on the controller. Actions, event handlers, timers, settings, roles, terminal panes, storage, host calls (`exec`, `read_file`, `list_dir`, `spawn`, labels, messaging, notify). |
| **UI part** | Runs in fleet-gui's own wasmtime. Views (declarative and canvas), slot placements, keys, palette, link handlers, themes, sidebar grouping. No side effects of its own. |
| **Manifest-only** | Either part may have no code: actions that run an argv or open a pane, keys, palette entries, themes and so on are pure TOML. |
| **Built-in module** | git-worktree and projects: native Rust in fleetd, held to the same manifest, capabilities and `Host`. |

The `fleet` CLI and other non-GUI clients see only core parts (actions, with views printed as text, as today).

## 2. Package, install, trust

- **Location:** `~/.fleet/modules/<name>/`. No repository-local modules: code an agent can edit must not become trusted code (the same reasoning as keeping macro-agent roles in `~/.fleet/roles`).
- **CLI:** `fleet module ls | add <path|git-url> | update <name> | rm <name> | enable <name> | disable <name> | reload [<name>]`. `add` pins the git commit and a content hash of the package; `update` shows the diff of capabilities.
- **Management is the user's.** Agents cannot add, update, configure, enable or remove modules.
- **Capabilities** are declared per part and approved on install (CLI prompt or GUI sheet); an update that adds one needs approval again. A manifest-only part declares them too (a key running `exec:gh` needs `exec:gh`). Carried over from 0007/0092: `exec:<bin>` (`exec:*`), `fs:read:<prefix>`, `spawn`, `labels:<prefix>` (one per module), `storage:own`, `net:<host>`, `notify`. New: `action:<module>.<action>` (wildcards allowed), `ui:pane`, and in M7 `secret:<name>`.
- **No registry or marketplace** in v1.
- **Reload is live:** `fleet module reload` or saving a module's settings swaps the module. Calls in flight finish on the old instance; new calls go to the new one. No daemon restart.
- **Versioning:** WIT packages `fleet:module/core@1` and `fleet:module/ui@1`. A manifest names the major it targets; the host supports the current major and the previous one for one milestone. The manifest format has `schema = 1`.

## 3. Manifest

```toml
# ~/.fleet/modules/k8s/module.toml
schema = 1
name = "k8s"
version = "0.1.0"
api = "fleet:module@1"
description = "Kubernetes pods, logs and exec"

[core]
wasm = "core.wasm"                 # or: command = ["./k8s-core"]  (subprocess)
capabilities = ["exec:kubectl", "storage:own", "notify", "labels:k8s.", "ui:pane"]

[[core.actions]]                   # manifest-only action: no wasm needed
name = "k8s.exec"
title = "Exec into pod"
callers = ["user"]
pane = ["kubectl", "exec", "-it", "{pod}", "--", "sh"]
params = [{ key = "pod", kind = "string", required = true }]

[[core.timers]]
name = "refresh"
every = "15s"                      # or: cron = "0 9 * * 1-5"

[[core.events]]
on = "agent.state"
selector = "project=infra"

[core.settings]
context = { kind = "string", default = "", help = "kubectl context" }
namespace = { kind = "string", default = "default" }

[ui]
wasm = "ui.wasm"
capabilities = ["action:k8s.*", "action:git-worktree.new-agent"]

[[ui.slots]]
slot = "sidebar"
view = "pods"
title = "Pods"

[[ui.slots]]
slot = "pane"
view = "cluster-map"               # a canvas view

[[ui.keys]]
key = "cmd-k p"
run = "view:pods"

[[ui.palette]]
title = "k8s: restart deployment"
run = "action:k8s.restart"

roles = ["roles/sre.toml"]
```

Everything is optional except the header. Settings use 0092's `ParamSpec` kinds; values live in `~/.fleet/config.toml` under `[modules.<name>]` and in GUI Settings, and the core part reads them through the host.

## 4. Core part

- **Actions:** 0092's `ActionSpec`, validation, owned label prefix and caller rules, unchanged. Action names are prefixed by the module name. Actions whose `callers` include agents also appear as **MCP tools** on the agent's channel, filtered by scope and role.
- **Manifest-only actions** run an argv (`run = [...]`, needs `exec:<bin>`) or open a terminal pane (`pane = [...]`, needs `ui:pane` and `exec:<bin>`), with `{param}` substitution as single argv elements (never through a shell).
- **Events are observe-only:** `agent.spawned`, `agent.state` (working / waiting / done / error / exited), `agent.exited`, `agent.labels`, `agent.reported`, `agent.message`, `spawn.pending`, `module.settings`, and **timers** (interval or cron). Subscriptions take a label selector. Delivery is asynchronous through a bounded per-module queue that coalesces per agent and drops the oldest on overflow (the handler is told how many it missed). No PTY output or keystroke events. A handler reacts through host calls.
- **Calling other modules:** only through `RunAction`, with `action:<module>.<action>`. No shared state, no custom events in v1.
- **Nodes:** host calls that touch a node use the controller's local node by default; an action may take a `node` param kind, and an event handler gets the event's node.
- **Credentials:** until M7, modules use the node's environment (`kubectl` config, `gh auth`) through `exec`.
- **Storage:** 0092's per-workflow KV, renamed `module_kv`, same limits.
- **Roles:** role files a module ships rank below the user's own (`~/.fleet/roles` and presets) and above built-in and project roles: user > preset > module > built-in > project.
- **Subprocess cores:** the core WIT interface as JSON-RPC over stdio; every host call still goes through the daemon's capability checks; same timeouts and auto-disable.
- **Terminal panes are not agents:** a module pane's PTY lives in fleetd like every terminal, tied to the pane's lifetime, and never appears in `fleet ls`, the graph or quotas. Agents cannot message it.

## 5. UI part

- **Runs in fleet-gui**, in its own wasmtime, on a worker thread. It produces view trees and canvas command lists; the render thread only draws the latest one.
- **Gets** a read-only client API (agents, labels, projects, the events it subscribes to), action calls (its own core part's, and others' with `action:` capabilities), and the **private core↔UI channel**:
  - `call(method, bytes) → bytes`: UI asks its core part;
  - `push(topic, bytes)`: core part sends to every connected GUI's UI part, coalesced per topic when a GUI falls behind.

  Payloads are opaque bytes (the SDK defaults to JSON). No other module or agent sees the channel.
- **Distribution:** the GUI fetches each enabled module's `ui.wasm` from the daemon on connect and caches it by content hash. A GUI connected to a remote daemon gets that daemon's modules.
- **View vocabulary** (rendered natively): the existing Diff, Table, Text views; layout (rows, columns, splits, tabs, scroll), tree, list, key-value, Markdown, live log stream, charts and sparklines, images, badge and progress, inputs, Button (runs an action), Form (collects params, runs an action), keyboard focus and shortcuts within a view. A module may push a new tree any time; fleetd diffs it. Interaction goes through actions or the channel; views have no other callbacks.
- **Canvas:** a view whose content is draw commands (rects, text, paths, images, clips, transforms) with mouse, scroll and key input sent back. At most 30 fps per module; intermediate frames are dropped.
- **Slots:** palette, agent context menu, agent row (badge and a small inline view), sidebar panel, tab or split pane (view, canvas or terminal pane), status bar, toasts, popover/overlay (opened by a key), agent inspector. The user's layout config decides which module fills which slot, in what order, or hides it.
- **Built-in UI:** modules may contribute **themes** and **sidebar grouping and sorting**; they cannot replace or hide built-in panels.
- **Keys:** modules suggest bindings; the user's keymap wins and can rebind or disable them. Two modules suggesting the same key both lose it and Settings shows the conflict. A focused module view or canvas gets keys first, except a reserved set (palette, pane and tab switching, close, quit) that the user can edit.
- **State:** a UI part has no storage. Durable state goes through its core part; visual state (collapsed, scroll, sizes) is saved by the GUI per module and slot.
- **Link handlers:** a pattern in the manifest routes matching terminal links to an action or a view.

## 6. Limits and failure

| | Core (WASM or subprocess) | UI |
|---|---|---|
| Memory | 64 MiB default | 64 MiB default |
| Per-call timeout | action's own timeout; handlers 5 s | per call, epoch-based |
| Concurrency | 4 calls per module | one worker per module |
| Faults | 5 faults or timeouts in 10 min → auto-disabled, notification, one-click re-enable | trap → error tile with Reload; same auto-disable rule |

A module can never crash fleetd or fleet-gui.

## 7. Performance

- **No modules enabled → no work** at startup or idle (the registry stays lazy, like 0092's).
- Event dispatch runs on its own task, never on the PTY, input or render paths.
- New benchmarks: module cold load, action call overhead (native and WASM), event fan-out to 10 modules, GUI frame time with 10 module views, GUI frame time with one canvas at 30 fps. **The user sets their budgets after the first measurement**; no agent records or accepts baselines (CLAUDE.md, [0014](../../decisions/0014-performance-gate.md)).

## 8. Renames

| Now | Becomes |
|---|---|
| `fleet-workflow` crate | `fleet-module` (manifest, capabilities, params, the `Module` and `Host` traits, registry) |
| `Workflow` trait | `Module` (core part) |
| `workflow_kv` table | `module_kv` (schema bump, data migrated) |
| `[workflows.git-worktree]` config | `[modules.git-worktree]` (the old key is read with a deprecation note for one milestone) |
| planned `fleet-plugin-host` | `fleet-module-host` (wasmtime and subprocess hosts in fleetd); the UI host lives in `fleet-gui` |
| — | `fleet module …` CLI |

Unchanged: `ListActions`, `RunAction`, `ActionSpec`, views, `fleet action`, `fleet wt`, `fleet project`.

## 9. Authoring

- The WIT is published in the repository. **Rust** (wit-bindgen) is the one official SDK in v1, with a template for core-only, UI-only and both. Other component-model languages work but are not supported in v1.
- Manifest-only modules and subprocess cores cover quick scripting.

## 10. Delivery

| Stage | Scope |
|---|---|
| **Spike** (alongside M5.1) | gpui canvas: draw-command rendering and input at 30 fps from a worker, measured against frame-time budgets; decides the canvas command set. |
| **M5.1 Core host** | Renames; manifest and loader; `fleet module` CLI and installer (pinning, approval); capabilities; core WIT; WASM and subprocess hosts; actions incl. manifest-only; events, timers; settings; module roles; terminal-pane actions; live reload; limits and auto-disable; git-worktree and projects ported; MCP exposure; core benchmarks. |
| **M5.2 UI host** | UI WIT; wasmtime in fleet-gui; view vocabulary; slots and layout config; keys, focus and reserved keys; palette, link handlers; themes and sidebar grouping; core↔UI channel; canvas; GUI benchmarks. |
| **M5.3 Proof modules** | GitHub PRs (PR list per project, CI badges on agent rows, open a task from an issue); the macro-agents set packaged (roles, keys, palette, supervisor view); then Kubernetes (pods tree, log stream, exec pane, port-forward actions, cluster canvas). |
| **M5c** (new) | Claude Code and Codex adapters, hook-based status: how node-side adapters fit the module package is M5c's decision. |

Each stage writes its own ADRs in 0181–0189 (numbers taken from main at writing time).

## Open for later stages

- Exact WIT signatures, the canvas command set (after the spike) and the view-tree diff format: M5.1/M5.2 ADRs.
- How node-side adapters (M5c) and node providers (M6) become module parts.
- Webviews stay out unless the canvas proves insufficient; that would be a new decision.
