# 0174 — Window glass: pane cards as clear as the sidebar

**Status:** accepted · 2026-12-01 (UI Improvements 3, issue #290)

**Amended by:** [0176](0176-window-glass-no-card-shadow.md): no card fill at any Window opacity, and no card shadow (gpui fills the shadow under the card).

**Amends:** [0161](0161-window-glass-key-window-and-cards.md) (the pane cards' alpha over window glass, and the contrast test for it).

## Context

After #270 (ADR 0161) the owner reported: "The terminal window still is not see through like the sidebar when liquid glass is enabled."

- **What fills the pane area under `GlassWindow`.** The card background (`theme.card`) is the only fill. The pane header has no background. The terminal element skips cells on the default background. gpui paints no content tint under window glass (`Backdrop::tint`). The dim veil shows only in focus mode. So the card's alpha decides how see-through the panes are.
- **The alpha was high.** ADR 0161 mapped Window opacity to a card alpha of 0.62–1.0, linearly. The owner's config has `window_opacity = 0.94`, which gave 0.905, so the panes were nearly solid. The sidebar has no fill at all under window glass.
- **The contrast model was the reason for the 0.62 floor, and it does not describe the screen.** The test models the glass as its tint over a plain white or black desktop. In that model, AA (4.5:1) over a white desktop needs a card fill of about 0.58 in the dark theme and 0.37 in light. Yet the sidebar's own text is at 1.6:1 there, and the owner reads it fine. The model leaves out what AppKit does to the glass in the key window (its `vibrantColorMatrix` fill, ADR 0161) and its blur, and neither can be modelled from public API.

## Decision

- **No fill up to the default.** Under `GlassWindow`, `glass_card_alpha` is `GLASS_CARD_FLOOR` = 0 for Window opacity at or below the default (0.84), the same as the sidebar.
- **Eased in above the default.** From the default up to the highest setting (1.0) the alpha rises quadratically, `t²`, to opaque. Half way (0.92) it is 0.25, at 0.94 about 0.39, and at 1.0 the cards are opaque. Eased, so a step above the default keeps most of the glass.
- **Separation by border and shadow.** The cards keep their border, shadow and focus ring. Cells with their own background, the cursor, the selection and find highlights still paint as before.
- **The contrast test is a parity test.** In the same model (tint over a white or black desktop), text and terminal text on a glass card never read worse than the same colour on the sidebar's bare glass, at every setting and in both themes. The one exception is where both already reach AA. At the highest setting the cards keep AA over either desktop. The model cannot promise AA on bare glass, for the sidebar or the panes, so the owner's eye decides.
- **Unchanged:** Off and Sidebar and bar (0.97/0.98 cards); Reduce Transparency (opaque).
- **The Settings hint** for Window opacity under window glass says that the panes are clear up to the default.

## Consequences

- Below the default, Window opacity no longer changes the cards under window glass. It still sets the glass tint's alpha (`glass_tint` takes the window tint's alpha).
- Everything else that fills with `theme.card` (the diff pane, the graph's agent cards) is just as clear under window glass.
- Needs the owner's eye (screen capture is not available to agents).
- Performance: one token value changes; no new work per frame. Not measured (`PERF_CI` is off, [0041](0041-perf-ci-switch.md)).
