# 0166 — GUI: tab labels name the agent

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #229). Amends [0061](0061-gui-workspace-tabs.md) ("Strip").

## Context

0061's strip labelled a tab with its number and the program its focused pane shows, so a fleet of Claude agents read "1 claude 2 claude 3 claude". The sidebar, the palette and the graph name an agent by its title ([0052](0052-agent-names.md)).

## Decision

- A tab's label is its number, then the **title** of its focused pane's agent (`tab_title`: its `name` label, else the pane's OSC title, else the program), as elsewhere: "2 rust-fox".
- The title is cut to `TAB_TITLE_MAX` = 20 characters, the last one "…" (`core::tabs::tab_label`). A tab whose focused pane shows nothing is its number alone.

## Consequences

- Renaming an agent renames its tab. No needs-you dot on hidden tabs yet; the sidebar and badges still show who needs you.
