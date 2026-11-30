# 0162 — GUI: a click on a sidebar chip shows the agent; ⌥-click filters

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #255). Amends [0087](0087-gui-edit-labels.md) ("Chips filter"); applies to the role chip of [0135](0135-m4b-gui-roles.md) too.

## Context

0087 made a plain click on a row's label chip filter the sidebar, and stopped the click there. With several labels the chips wrapped onto several lines and covered much of the row, so a click meant to show the agent often filtered the sidebar instead. The tooltip (`key=value`) did not say that a click filters.

## Decision

- **A plain click on a chip is the row's click.** It shows the agent; ⌘-click and ⇧-click still pick rows (ADR 0083). The chip does not handle it.
- **⌥-click filters.** It adds the chip's word (`key=value`, or `role:<name>` for the role chip) to the sidebar filter, and a second ⌥-click takes it out (`core::labels::chip_filter`, unchanged). The click then stops at the chip.
- **The chip's right-click menu** (instead of the row's): **Filter by `key=value`** (the same toggle) and **Copy `key=value`**.
- **The tooltip** reads "`key=value` — ⌥-click to filter".
- **One line of chips.** The role chip, then the label chips by key, as many as fit, then a **+N** chip whose tooltip lists the rest, one per line. A click on +N is the row's. The row's height no longer grows with the label count.
  - The chips are chosen before gpui lays out the text, so the fit is an estimate in caption columns (`core::labels::chips_that_fit`, with the sidebar's fixed width and the row's tree depth); the line also clips, so a wrong estimate never wraps.

## Consequences

- Filtering by a label takes a modifier or the menu; the filter field still takes `key=value` typed.
- A label that does not fit is only in the +N tooltip and the Edit Labels sheet.
