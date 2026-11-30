# 0168 — Agents may copy with OSC 52, write only, in view

**Status:** accepted · 2026-11-30 (issue #220, umbrella #216)

**Builds on:** the client-only replies of fleet-term's `Terminal::new_client` (kitty and colour queries are answered on the client, never the node). Related: the bell (`take_bell`, issue #32), which takes the same path from the client terminal to the app.

## Context

OSC 52 (`ESC ] 52 ; c ; <base64> BEL`) is how neovim, helix, tmux and many agent CLIs copy text to the system clipboard, including over SSH. alacritty parses it into `Event::ClipboardStore`, but fleet-term's listener dropped every event it did not know, so these copy commands silently did nothing in a fleetd pane. The same sequence with `?` asks the terminal to send the clipboard back (`Event::ClipboardLoad`), which would let any agent read whatever you copied last: a password, a token.

## Decision

- **Only the client terminal queues a store.** `Terminal::new_client` keeps the text of the newest `ClipboardStore` (`c`, and `p`/`s`, since macOS has one clipboard); `Terminal::take_clipboard()` returns and clears it. The node terminal ignores it: the node is headless and is not where you sit. Newest wins: several copies between two frames are one copy.
- **A load is never answered**, on either terminal. alacritty's default (`Osc52::OnlyCopy`) already never sends `ClipboardLoad`; the listener names it explicitly so a config change cannot turn it into a reply.
- **The GUI writes the clipboard in view.** When a pane changes, the app takes the pane's clipboard text with its bell, writes it to the clipboard and shows the neutral notice "‹agent› copied N characters to the clipboard", so no agent changes the clipboard unseen.
- **A setting turns it off:** `[gui] agent_clipboard` (default `true`). Off, the text is taken and dropped, with no notice. It is a `settings::Change` (`AgentClipboard`) and saved like the other keys; with a switch in Settings → General → Agents ("Agents may copy").

## Consequences

- Copies from a peek or the graph panel's preview are not written (only panes in the layout are); they are previews, not where you work.
- A copy that arrives while the pane is detached is lost with the client terminal on reattach; snapshots and history never replay it.
- The notice replaces the current neutral notice, like any other.
