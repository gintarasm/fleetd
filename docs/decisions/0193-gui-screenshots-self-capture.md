# 0193 — GUI screenshots for agents: the app captures its own window

**Status:** accepted · 2026-12-03 (issue [#320](https://github.com/gintarasm/fleetd/issues/320))

## Context

Agents working on the GUI need screenshots of a fresh build (before/after, light/dark, window glass). When an agent ran a test build and captured it (`screencapture`), macOS asked for the **Screen Recording** permission for "fleetd", although it had been granted. The prompt also blocks an unattended agent.

**Cause (confirmed 2026-12-03).** TCC attributes the capture to the responsible process, the app that started the agent's process tree: `fleetd` in `/Applications/fleetd.app`. Every binary we build is ad-hoc, linker signed (`codesign -dvvv`: `Signature=adhoc`, `flags=0x20002(adhoc,linker-signed)`, `TeamIdentifier=not set`), and an ad-hoc signature's designated requirement is its code hash alone (`codesign -d -r-` on the installed app: `designated => cdhash H"5340…"`). TCC keys a grant on that requirement, so each `scripts/install.sh` or `bundle-macos.sh` yields a new cdhash and the old grant no longer matches; rebuilding `fleet-gui` in a worktree changes its cdhash too (two rebuilds here: `20d803ee…`, `6e8065e8…`). A process without the permission (`CGPreflightScreenCaptureAccess()` false under fleetd) cannot capture other apps' windows.

## Options

1. **Self-capture inside the app.** A process may read the window server's image of its *own* windows without the permission. Checked on macOS 26.6: `CGWindowListCreateImage` with `kCGWindowListOptionIncludingWindow` on our window number returns its pixels, with no prompt, while preflight stays false. It captures what the window server composites, so the gpui Metal layer and AppKit's glass views are included. Not included: other apps' windows and the desktop behind a see-through window (they are not ours), so blur and glass keep their alpha.
2. **Stable signing for dev builds.** A self-signed identity in the login keychain would give every build one designated requirement and keep the grant. It needs the user to create and trust a certificate (keychain change) and to grant once; and every worktree build would have to be signed with it. It still captures through TCC, so a revoked or reset grant prompts again.
3. **Headless gpui test rendering.** No window server, so no glass or AppKit views; layout only, and a second rendering path to keep working.

## Decision

1. **Option 1.** `fleet-gui --snapshot <png>` opens the window as usual (floating above other windows on every Space, like bench mode, since an occluded window presents no frames), waits for the agent list, shows `--open <ids>` in panes (the first in the focused pane, the rest in splits), lets it draw for `--settle-ms` (default 1500), writes the PNG of its own window at the display's scale without the shadow, prints `<path> <w>x<h>` and exits 0. `--theme light|dark|system` and `--glass off|window|chrome` override `[gui]` for that launch only. It exits without the quit handler, so nothing of the launch is saved. Exit codes: 3 no fleetd, 4 no shot within 30 s (locked screen, sleeping display), 5 capture or write failed.
2. `CGWindowListCreateImage` is looked up with `dlsym`: the macOS 15 SDK marks it unavailable in favour of ScreenCaptureKit, which lists windows only with the permission. If a future macOS drops the symbol, `--snapshot` exits 5 and we revisit (read back the Metal drawable, or option 2).
3. **One command for agents:** `scripts/gui-shot.sh [--theme …] [--glass …] [--open IDS] [--out PNG] [--setup SCRIPT]`. It builds (debug), starts a throwaway fleetd in a temporary state directory, spawns fixture agents (1 `lead` with child 2 `helper`, 3 `asker` with an open question, 4 `done`, exited), runs the snapshot and stops the daemon (its agents end with it). The fixed window size (1200×760 pt), fixtures and settings make before/after shots comparable. `--setup` replaces the fixtures; `--state-dir` points at a running daemon instead (nothing started or stopped).
4. **Where shots go:** `--out`, default `$TMPDIR/fleet-gui-shots/`; never into the repository.
5. Option 2 is not done; nothing touches TCC or the keychain.

## Consequences

- No permission prompt, however often the GUI is rebuilt, and nothing for the user to grant.
- Glass and blur shots show the window's own pixels over transparency, not over the desktop. The see-through areas are visible as alpha; the exact desktop-dependent look still needs a person's eye.
- Snapshot mode adds hooks next to bench mode's (window opened, connected, agents listed, connect failed); both stay off unless asked for.
