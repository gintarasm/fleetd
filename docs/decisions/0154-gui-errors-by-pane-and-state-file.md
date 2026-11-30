# 0154 — GUI errors: launch failures by pane, a bad state file kept aside, observers follow restarts

**Status:** accepted · 2026-11-30 (issues #240, #241, #244; part of #216)

## Decision

- **A launch failure names its pane.** A spawn or restart into a pane that fails (fleetd's error reply, or a deferred launch that expired unsent) is `UiEvent::LaunchFailed { pane, text }`, sent by that pane's connection (`core/pane_link.rs`). Only that pane stops saying "starting…" (`PaneSync::launch_failed(pane)`); every other pane's launch goes on. `UiEvent::Error` is a toast and nothing else: a refused Remove, "not connected to fleetd", a failed rename or label edit no longer clears any pane's "starting…".
- **A bad `gui-state.toml` is kept, and shown.** When the file exists but cannot be read or parsed, `GuiState::load_reporting` renames it to `gui-state.toml.bad-<unix seconds>` before the defaults are used, so the next debounced save cannot overwrite it, and the error toast names the backup (as a bad `config.toml` is shown, since stderr is unseen from the Dock). A missing file is no error. Should the rename fail, the toast says so. Unknown or bad entries inside a parseable file are still dropped one by one (the lenient fields), not treated as corruption.
- **A failed save is shown** in the error toast too, once, until a save works again (a failing disk must not re-raise the toast on every debounced save).
- **The peek and the graph's terminal panel follow their agent** (0103, 0105). On `AgentRemoved` with a successor, `AppState` attaches `PEEK_PANE` / `GRAPH_PANEL_PANE` to the new id on the same connection and stores it; with none, it closes them. The views ask the app which agent they show (the peek) or follow it (the panel; it emits `Gone` and the graph drops it). The peek is closed by the list only while it shows the agent it opened on: a successor may not be listed yet when `AgentRemoved` arrives.

## Consequences

- Nothing on the render or PTY path changes.
- Backups accumulate only when the file goes bad; the user deletes them.
