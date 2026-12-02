# 0180 — Modules: one package, a core part in fleetd and a UI part in fleet-gui

**Status:** accepted · 2026-12-02 (the user's answers in a design grilling, umbrella [#299](https://github.com/gintarasm/fleetd/issues/299); the detailed design is in [the modules spec](../superpowers/specs/2026-12-02-modules-design.md))

**Amends:**
- [0007](0007-plugin-system.md): "plugin" becomes **module**. A module is one package that may contribute many things, not one plugin per kind. UI goes beyond the declarative view tree: rich native views, a sandboxed canvas and module-owned terminal panes. Plugin UI no longer runs on the controller; a module's UI part runs in the GUI.
- [0025](0025-core-knows-agents-workflows-own-hierarchy.md): workflows stop being a separate kind. Everything a workflow did is a module's core part; git-worktree and projects are built-in modules.
- [0090](0090-m4-workflows.md) / [0092](0092-workflow-host-and-run-action.md): the `fleet-workflow` crate, `Workflow` trait and `workflow_kv` table become `fleet-module`, `Module` and `module_kv`. Actions (`ListActions`, `RunAction`, `ActionSpec`, views, `fleet action`) keep their names: an action is one thing a module contributes.

**Reserves:** ADRs 0181–0189 for the stages below.

## Context

0007 planned WASM plugins in fixed kinds (adapters, providers, hooks, declarative UI) and 0025 added workflows as one more kind; M4 shipped the workflow host with native built-ins only. The user wants fleetd to be tunable to how they work, the way [herdr](https://herdr.dev/docs/preview/plugins/)'s plugins are: one installable unit that adds actions, event handlers, keybindings, panes and link handlers. Herdr gets rich ("game-like") UI from terminal panes running the plugin's own TUI. The user also wants native rich UI, for example a Kubernetes integration.

## Decision

1. **Module = one package, up to two parts**, one `module.toml`, one approval:
   - **core part:** runs in fleetd on the controller. Contributes actions, observe-only event handlers, timers, settings, role files and terminal panes. It is a WASM component (`fleet:module/core@1`), a subprocess speaking the same interface as JSON-RPC over stdio, or manifest-only.
   - **UI part:** runs in fleet-gui's own wasmtime. Contributes views (rich declarative and canvas), slot placements, keybindings, palette entries, link handlers, themes and sidebar grouping. It is a WASM component (`fleet:module/ui@1`) or manifest-only. It has no `exec`, filesystem or network access: it reads fleet state through a read-only client API, calls actions, and talks to its own core part over a private channel.
2. **WASM first, subprocess fallback for core parts only, and manifest-only modules.** Binding a key, adding a palette entry or opening a pane needs no code.
3. **UI:** terminal panes, a rich declarative view vocabulary rendered natively, and a canvas (draw commands plus input, at most 30 fps per module). No webviews; modules ship no native code. Every GUI surface is a named slot, and the user's layout config has the final say. Modules may theme the app and regroup the sidebar, but not replace built-in panels.
4. **Trust:** modules live in `~/.fleet/modules/<name>/` only, never in a repository. `fleet module add <path | git-url>` pins a commit and a content hash. Only the user installs, configures, enables or removes modules. Capabilities are declared in the manifest (manifest-only parts included), approved on install, and approved again when an update adds one. Agents may call actions whose `callers` include agents, through `fleet action` and as MCP tools.
5. **Isolation:** per-module memory cap and per-call timeouts, at most 4 concurrent calls, auto-disable after 5 faults in 10 minutes. UI-part code never runs on the GUI's render thread; a trap shows an error tile. A focused module view gets keys first, except a reserved set the user can edit.
6. **Built-ins** (git-worktree, projects) stay native Rust in the daemon, behind the same manifest, capability checks and `Host` interface.
7. **Performance:** the module host does no work when no module is enabled. New benchmarks cover module cold load, action call overhead, event fan-out and GUI frame time with module views and a canvas. The user sets their budgets after the first measurement.
8. **Roadmap:** M5 becomes **Modules**: M5.1 core host, M5.2 UI host, M5.3 proof modules (GitHub PRs, the macro-agents set as a module, then Kubernetes), plus a canvas spike alongside M5.1. Agent adapters and hook-based status move to a new **M5c**. Node providers stay in M6. How adapters (node-side) and providers fit the module package is decided by M5c's and M6's ADRs.

## Consequences

- 0007's capability list carries over and gains `spawn`, `labels:<prefix>`, `action:<module>.<action>`, `ui:pane` and, in M7, `secret:<name>`.
- `plan.md`'s Plugins section, crate table and M5 row change to match.
- The macro-agents role set can ship as a module (roles, palette entries, keys); user role files still win over module roles.
- Plan.md's "scheduled automations" (Later) is covered by core-part timers.
