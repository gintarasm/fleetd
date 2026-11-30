# 0173 — GUI: Settings Reset to default, Saved mark, Escape, row errors, disabled controls explained

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #259 of #256)

**Builds on:** [0163](0163-gui-settings-layout.md) (the shared row), [0152](0152-gui-text-entry-and-sheet-errors.md) (per-field errors), [0049](0049-gui-liquid-glass.md) and [0161](0161-window-glass-key-window-and-cards.md) (glass, Window opacity under glass).

## Decision

- **Reset to default (↺).** Every row that writes a `[gui]` key (`core::settings::RESETTABLE`: every key but `connection` and `presets`) shows ↺ after its control while the value differs from `GuiConfig::default()`. "Differs" is decided by applying the default's own `Change`, so an out-of-range hand edit counts too. Reset **removes the key** from `[gui]` instead of writing the default, so a later change of the default reaches the user. Every other key and comment stays; a comment line over the removed key moves to whatever follows it (the next key, the next table, or the end of the file). The default applies live, as a change does. ↺ is a Tab stop after its control.
- **Saved mark.** A text field shows "✓ Saved" beside it for 1.6 s, only when its commit **changed the value**; a blur commit that changed nothing (a click elsewhere) shows nothing. It fades in, unless motion is reduced.
- **Escape** in a field whose text is not the saved value puts the saved value back and writes nothing; it also clears that field's error. In a clean field Escape does nothing.
- **Errors on their row.** A switch, choice, step or reset that cannot be saved shows why under its own row's control, one at a time; the error pinned under the pane is left for failures that belong to no row (Open config.toml).
- **Disabled controls say why.** Decided in `core::settings` from `SystemFlags` (Reduce Transparency, liquid glass available, Reduce Motion), which the Settings window reads from AppKit unless a test sets them:
  - Reduce Transparency turns off Liquid glass, Blur and Window opacity, each saying so.
  - Before macOS 26, Liquid glass is off: "Needs macOS 26; the blur is used instead".
  - With glass over the whole window, **Blur is off** (the window is transparent, not gpui-blurred, so the radius does nothing). **Window opacity stays on** and says it sets how solid the terminal panes are under the glass (it sets the pane cards' alpha since #270).
  - A font-size step button at the end of the range is off; the row says which end.
  - Projects' Save is off while saving and reads "Saving…".
- **A click on a field keeps its focus.** The window's own mouse-down (which ends editing by focusing the window) stops at every Settings text field, so the click focuses the field and typing goes in.

## Consequences

- `core::config::remove_gui_keys` joins `save_gui_values`.
- gpui 0.2.2 never clears a frame's debug bounds, so the tests check absence on state (`shows_reset`, `saved_mark`, `row_error`), never by a selector's missing bounds.
- Performance: Settings is a separate window, off the panes' per-frame path. Not measured (PERF_CI off, [0041](0041-perf-ci-switch.md)).
