# 0152 — GUI: text boxes for the first task and Answer, New agent's folder check, Back, per-field errors

Status: accepted (2026-11-30, UI Improvements 3: #232, #233, #234, #239).

**One-line fields.** A run of line breaks becomes one space, so pasted lines do not join into one word. ⌘V no longer keeps only the first line: it drops the copied text's last line break and takes the rest. A Return that nothing handles still types nothing.

**Text boxes.** New agent's first task and the Answer sheet's own-words field are text boxes like Send to Agents' message (ADR 0083): Return adds a line and ⌘Return submits. This is an exception to ADR 0101's "Return is the sheet's default button": it holds everywhere in these sheets but in the box. The first task still goes as one argument (a role's `prompt`), line breaks and all.

**New agent's folder.** fleetd uses a spawn's folder as given, so the sheet checks it before closing. Local: a leading `~` is expanded, and the folder must be a full path to one that exists. Remote: the folder is passed as typed, except that a leading `~` is refused. A blank folder with a role still means the role's own.

**Run Action.** A failed run shows the same question (or refusal) again. A destructive action's question, reached from its form, has **Back**; Back and Escape return to the form as filled in. Cancel still closes the sheet.

**Settings.** Each text field has its own error, under it, cleared only when that field applies. Text that cannot be applied (it does not parse, or the file cannot be written) stays in the field. The line at the bottom of the window is for switches, choices and steppers.
