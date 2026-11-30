# 0163 — GUI: Settings layout (sidebar, scrolling grouped sections, resizable window)

**Status:** accepted · 2026-11-30 (UI Improvements 3, issue #257 of #256)

**Amends:** [0044](0044-gui-settings-window.md) (fixed size, the section list, Behaviour) and [0101](0101-gui-keyboard-navigation.md) (the section tabs' keys).

## Context

The Settings window was 620×520 and could not be resized. Its content did not scroll: Roles and Keys capped their lists at the window height minus a constant, and rows added by #243 and #252 would clip. The section tabs reused the segmented control, so they looked like the Theme picker under them. Hints sat in a 190 px column under each label and wrapped to several lines. Appearance mixed window chrome with the terminal font, and Behaviour mixed terminal input with app behaviour. Projects lined its labels up at 120 px, the other sections at 190 px. Settings always opened on Appearance, centred. The user chose a System Settings–style sidebar on 2026-11-30 (#256).

## Decision

- **Layout.** A sidebar (160 px) lists the sections; the rest of the window is one pane that scrolls vertically and shows the section's title and then its groups. A failed change's error is pinned under the pane, so it shows wherever the pane is scrolled.
- **Sections:** General, Appearance, Terminal, Agents, Roles, Projects, Keys.
  - **General** (was Behaviour): Agents (Confirm before killing, Notifications, Celebrate success) and Window (Focus mode, Motion).
  - **Appearance:** Theme, Liquid glass, Blur, Window opacity.
  - **Terminal** (new): Text (Font, Font size, Cursor blink) and Keyboard (Option as Meta; its hint is the group's footer).
  - **Agents:** New agents (Default command, Default folder).
  - Roles, Projects and Keys keep their content, now in groups; their lists no longer cap their height, since the pane scrolls.
- **One row and one group, shared** (`controls::setting_row`, `controls::setting_group`). A group is a small-caps header, an inset box of rows with a line between them, and a footer under the box. A row is a label in a 160 px column, then the control with its hint and any notes under the control, never under the label. Notes are where per-field errors (ADR 0152) go, and where later notes such as the notification permission (#243) go. Any element can sit in a group's box, so role, project and shortcut rows use the same box. Projects' form uses the same rows and label width as the other sections.
- **Window.** Resizable, at least 680×480, 720×560 on a first open.
- **Remembered** in `gui-state.toml`: `settings_section`, the section shown last, and `settings_frame`, the window's frame (its corner relative to its display, its size, and the display's UUID). Settings opens on that section, and in that frame while its title bar would be on that display; otherwise at the saved size, centred. `open_settings_at` still opens on the section it names. A frame is not recorded while the window is full screen. An unknown section or a malformed frame reads as none.
- **Keyboard** (amends 0101). The sidebar is one Tab stop, the first one. ↑ and ↓ in it move between the sections without wrapping. ⌘[ and ⌘] move to the previous or next section from anywhere in the window. The section tabs are no longer a segmented control, so ← and → no longer switch sections.

## Consequences

- 0044's table is corrected: `notifications` defaults to `false`, as `GuiConfig` has had it since #32.
- #258 (sliders, missing settings, Open config.toml in the sidebar's footer), #259 and #260 (the Keys filter and groups) build on the shared row and group.
- Performance: Settings is a separate window and nothing here is on the panes' per-frame path. Not measured (PERF_CI off, [0041](0041-perf-ci-switch.md)).
