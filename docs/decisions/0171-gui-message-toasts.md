# 0171 — GUI: notices close on their own; errors queue until dismissed

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #237). Amends the error toast of [0031](0031-native-look.md) and the notice of [0135](0135-m4b-gui-roles.md); follows [0065](0065-gui-motion-feedback.md) (one timer, no ticking).

## Context

The window had one toast slot for an error and a neutral notice ("Saved role …", "fleetd restarted: …"). A notice stayed until clicked; an error hid a notice; a second error replaced the first; dismissing an error also cleared an unrelated notice. Escape did nothing and an error's text could not be copied.

## Decision

- **The queue is in the core** (`core::toasts`, toolkit-free and unit-tested): `Toasts` holds one notice and a list of errors.
- **A notice closes on its own** after 5 s (`NOTICE_TTL`), on one timer the app state schedules when a notice shows (as the exit toasts do, ADR 0065); a new notice replaces the old and restarts the timer. A click on it, or its ✕, closes it at once. "Show in Settings" (ADR 0135) stays.
- **Errors stay until dismissed.** They queue, most recent shown, with "+N more" when others wait behind it. At most 5 are kept (the oldest go). The same text again moves to the top instead of showing twice. A connection error is kept once (a new one replaces it) and is cleared by connecting, as before; switching target clears the queue, except a launch config error, as before.
- **The error card** has **Copy** (the shown error's text to the clipboard) and ✕ (that error goes, the next one shows). A click elsewhere on the card does nothing, so the text can be read.
- **Errors and the notice are independent.** Both show at once, bottom right, the notice above the error. An error never hides or clears the notice, and dismissing an error keeps it.
- **Escape closes the top toast** (the error shown, else the notice) when the keyboard is in the sidebar or its filter, before their own Escape. A terminal pane and a sheet keep Escape: programs in the terminal need it, and a sheet closes on it.

## Consequences

- `AppState` keeps `toasts: Toasts` instead of `error`, `notice`, `notice_shows_roles` and `error_is_connection`; `error()` is the shown error and `notice()` the notice's text. `dismiss_error` no longer touches the notice; `dismiss_notice` and `dismiss_top_toast` are new.
- The notice draws as `notice-toast`, the error as `error-toast` (with `error-toast-more`, `error-toast-copy`, `error-toast-close`).
- Performance: nothing on the idle path; one timer while a notice shows. Not measured (PERF_CI off, [0041](0041-perf-ci-switch.md)).
