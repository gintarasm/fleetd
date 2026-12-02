# 0177 — The GUI's model picker for role spawns

**Status:** accepted · 2026-12-02 (issue #280)

**Builds on:** [0170](0170-role-models.md) (role `models`, `SpawnRole.model`), [0135](0135-m4b-gui-roles.md) (roles in the GUI). It closes the two GUI gaps 0170 lists under "Duplicate in the GUI does not keep the model yet" and "Save as role in the GUI can keep `models`".

## Decision

- **New agent sheet.** A selected role with `models` gets a "Model" row, one button per model in the role's order. The first is marked "(default)" and is selected until the user picks another. `SpawnRole.model` is always the selected one; a role without `models` gets no row and no model. A pick stays while the same role stays selected (a newer list, "other vars"); another role starts on its own default.
- **Split chooser and palette** are unchanged: a role without vars starts at once, on its default model.
- **Duplicate** asks for the snapshot's model. If the role no longer lists it, the default is selected and the sheet says so (`sonnet is no longer in role "coder"'s models; haiku is selected`, or that the role offers none), as a restart's note does. Picking a model clears the note.
- **Save as role.** A copy of a role that lists `models` shows a **Models** field (comma-separated, the default first), prefilled from the base. Changing the command to a program without a model flag, or one that sets the model itself, is refused by the daemon's `SaveRole` check as before; the user clears or edits the field.
  - **Not dropped automatically:** that needs the daemon's program table (`roles::model_flag`) copied into fleet-gui, and a list would vanish without the user seeing it.
  - A copy of a role without `models`, and a save from a running agent or from the sheet's fields, shows no field, as before.

## Consequences

- No proto or daemon change.
- "Edit as command" still fills the role's `program`, without a model flag.
- Perf not measured (`PERF_CI` off). Nothing new runs at idle or per frame beyond the picker's buttons while the sheet is open.
