# 0176 — Window glass: no card fill and no card shadow

**Status:** accepted · 2026-12-02 (follow-up to issue #290)

**Amends:** [0174](0174-window-glass-clear-pane-cards.md) (the card alpha above the default Window opacity) and [0161](0161-window-glass-key-window-and-cards.md).

## Context

After #291 (ADR 0174) the owner reported on 2026-12-02 that under `glass = "window"` the terminal panes are still not see-through, and that clicking a pane only makes it darker.

Both earlier fixes changed only `theme.card`'s alpha. Two other things kept the panes dark:

- **The card's drop shadow fills under the card.** The pane card (and the diff pane) draw a `BoxShadow` in `theme.shadow`: black at 0.45 in dark, 0.18 in light. gpui's shadow shader draws a blurred rounded rect, and inside the rect its alpha is the full shadow alpha (`shadow_fragment` in gpui 0.2.2). Under an opaque card that is invisible. Under a clear card the pane area sits on a 45% black layer, while the sidebar sits on bare glass. This is why the card alpha changes never made the panes look like the sidebar.
- **The owner's Window opacity is above the default.** Their config has `window_opacity = 0.94`. ADR 0174 eased the card fill in above the default, which gives about 0.39 at 0.94. Over the shadow, the pane read as a near-solid block.
- **Darker on click (expected cause, not proven).** Nothing in our pane rendering changes with focus except the border (the focus ring) and, in focus mode only, the dim veil on the other panes (the owner's config leaves focus mode off). A click that activates the window makes it key, and in the key window AppKit lays its own fill over the glass (ADR 0161). Over our extra shadow layer and card fill, that most likely read as a dark block. With neither layer, the panes should take the same key-window look as the sidebar; the owner confirms on a build.

## Decision

- Under `Backdrop::GlassWindow`, `backdrop_tokens` sets the alpha of both `card` and `shadow` to 0, at every Window opacity. The panes have exactly the sidebar's fill: none.
- `glass_card_alpha` and `GLASS_CARD_FLOOR` are removed. Under window glass, Window opacity sets only the glass tint, which the sidebar and the panes share. Users who want solid panes can pick Sidebar and bar, or Off.
- The cards keep their border and the focus ring. Cells with their own background, the cursor, selection and find highlights paint as before.
- Unchanged: Off and Sidebar and bar (0.97/0.98 cards with their shadow); Reduce Transparency (opaque).
- The Settings hint for Window opacity under window glass says it sets the glass tint and that the panes are as clear as the sidebar.
- ADR 0174's "AA at the highest setting" goes away with the eased fill. The parity rule stays: the panes read exactly like the sidebar, because they are the same glass with nothing on it.

## Consequences

- Everything else that uses `theme.shadow` under window glass has no shadow: the diff pane card and its sticky file header.
- The graph's agent cards (`theme.card`) are clear under window glass at every setting.
- Regression tests in `core::glass`: under window glass card and shadow alpha are 0 across the Window opacity range, in both themes; elsewhere the shadow is unchanged.
- Performance: token values only; no new work per frame. Not measured (`PERF_CI` is off, [0041](0041-perf-ci-switch.md)).
