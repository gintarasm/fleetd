# 0161 — Window glass: AppKit's key-window fill, translucent pane cards

**Status:** accepted · 2026-11-30 (UI Improvements 3, issues #254 and #264)

**Amended by:** [0174](0174-window-glass-clear-pane-cards.md): the cards have no fill up to the default Window opacity (as the sidebar), and the contrast test is a parity test with the sidebar. [0176](0176-window-glass-no-card-shadow.md): no card fill at any Window opacity and no card shadow.

**Amends:** [0049](0049-gui-liquid-glass.md) (the glass tint under `window`, and the pane cards over window glass).

## Context

Two reports from the owner about `[gui] glass = "window"`:

- **#254.** Picking Window in Settings showed glass, but once Settings closed the window looked as if glass were off, while Settings still showed Window.
- **#264.** Under Window glass the terminal panes showed no glass, only the sidebar did.

What #254 turned out to be. Logging the window's views from the running app (macOS 26.6) showed that nothing of ours changes when Settings closes. The content view stays `[NSGlassEffectView "fleet.glass.window", GPUIView]`, and gpui does not add its blur view back. The glass keeps its frame, style and tint. Its private state values (`_subduedState`, `_variant` and the rest) do not change either. What does change is inside AppKit's glass. Its SwiftUI-hosted layer tree has a layer with a `vibrantColorMatrix` filter, which fills the glass shape (it is a portal of the shape). AppKit sets that layer's opacity to 1 while the window is key and to 0 otherwise. It does this with or without a tint, and in the `Regular` and `Clear` styles alike. The owner confirmed that glass "returns" when fleetd is in the background. So with Settings key, the workspace window was inactive and showed bare glass. Once the workspace was key again, AppKit's fill plus our tint (0.5 of the window tint) read as the old blur. Most of the window is pane cards at 0.97–0.98 alpha (#264), so the fill was all that was left to see.

No public API turns that fill off. We tried overriding the private `_windowChangedKeyState` in a subclass. It held only until the next update, because SwiftUI inside the glass view tracks the key state on its own. Private API is out anyway.

## Decision

- **We accept AppKit's key-window look.** The glass is not re-applied when the window is activated, because there is nothing to re-apply. The active window's glass is meant to look this way.
- **A lighter tint under window glass:** `GLASS_WINDOW_TINT_SHARE` is 0.35, where the chrome glass keeps 0.5 (`Backdrop::tint_share`). The full-window glass in the key window then carries less of our colour on top of AppKit's fill.
- **Translucent pane cards over window glass** (`core::glass::backdrop_tokens`). Under `GlassWindow` the card fill, which is still the terminal palette's background, takes its alpha from the **Window opacity** setting (`glass_card_alpha`). The lowest setting (0.76) gives `GLASS_CARD_MIN` = 0.62, the default (0.84) gives about 0.75, and the highest (1.0) gives an opaque card. Window opacity had no effect under window glass before (gpui paints no window tint there), so this gives it one. Cells with a non-default background are still painted opaque by the terminal element, and default cells are not painted, so the glass shows through the terminal text area.
- **Off and Sidebar and bar are unchanged** (0.97/0.98 cards). **Reduce Transparency** still makes everything opaque.
- **Contrast.** The core test models the glass as its tint over a white or a black desktop and puts the card over it. Terminal text and UI text keep at least 4.5:1 (WCAG AA) across the whole opacity range, in both themes. On the blur, cards keep their 7:1. Over glass AA is the bar, because the desktop's own detail shows through the glass.

## Consequences

- #259 (Settings C) planned to disable the Opacity control under Window glass ("the glass sets its own tint"). With this decision the control has an effect there (the cards), so it should stay enabled and its note should say it sets how much the panes hide the glass.
- The look still needs the owner's eye: screen capture is not available to agents. Check the active and the inactive window, in dark and light, over a bright and a busy desktop.
- Performance: no new per-frame work. The card's alpha is a theme token, and the glass views are unchanged. Not measured (`PERF_CI` is off, [0041](0041-perf-ci-switch.md)).
