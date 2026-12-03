---
name: gui-screenshot
description: Launch and screenshot this repo's GUI (fleet-gui / fleetd.app) unattended, e.g. to see a GUI change working or to compare before/after, light/dark or window glass. Use whenever you need to run, show or screenshot the fleetd GUI.
---

# Screenshot the fleetd GUI

One command, from the repository root (ADR 0193):

```sh
scripts/gui-shot.sh --theme dark --glass off --out /path/outside/the/repo/after-dark.png
```

- Builds `fleet-gui`, `fleetd` and `fleet` (debug), starts a throwaway fleetd in a temporary state directory with fixture agents, opens the GUI, writes a PNG of its window and exits. It prints `<path> <width>x<height>`; open the PNG with your image-reading tool.
- No Screen Recording permission and no prompt, also after a rebuild: the app captures its own window. Do not use `screencapture`.
- `--theme light|dark|system`, `--glass off|window|chrome`: for that shot only. Glass and blur keep their alpha (the desktop behind is not captured).
- `--open 1,3`: agents shown in panes (first focused, the rest in splits). Fixtures: 1 `lead` (child 2 `helper`), 3 `asker` (open question), 4 `done` (exited).
- `--setup my-fixtures.sh`: your own fixtures instead; the script gets `$FLEET` (the fleet CLI for the throwaway daemon: `$FLEET spawn --name x -- sh -c '…'`) and `$FLEET_BIN`.
- `--settle-ms MS` (default 1500), `--no-build`, `--state-dir DIR` (an already running daemon; nothing started or stopped). `--help` lists all.
- Shots go to `--out`, default `$TMPDIR/fleet-gui-shots/`. Keep them out of the repository.
- Exit 3: no fleetd; 4: no frame within 30 s (screen locked, display asleep); 5: capture failed.

Needs an unlocked, awake display (the window must draw). The window floats above other windows for the second or two it is open.
