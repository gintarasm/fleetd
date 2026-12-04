<p align="center">
  <img src="assets/logo/fleetd-wordmark.svg" alt="fleetd" width="360">
</p>

# fleetd

A fast agent fleet manager written in Rust. It runs CLI coding agents (Claude Code, Codex, Gemini CLI, …) in terminals that survive client crashes, on your machine and, later, on remote hosts. The design is in [`docs/plan.md`](docs/plan.md) and the decisions behind it are in [`docs/decisions/`](docs/decisions/).

**Status:** M0 through M3 are done: the local node, the macOS GUI and its daily-drive polish, and Satellite (agents spawning agents, `fleet tree`, the graph view, reports, mailbox, leases and questions). So are M4 (git worktrees and a diff view), M4b (roles), projects and M5.1, the [modules](#modules) core host (module UI parts are M5.2). Today you get a daemon (`fleetd`), a command-line client (`fleet`) and a macOS app (`fleetd.app`). Anything marked **TBD** below is planned but not implemented yet.

| Milestone | What | Status |
|---|---|---|
| M0 | Benchmark harness and CI perf gate | done |
| M1 | Local node: PTYs, terminal state, scrollback, SQLite, protocol, `fleet` CLI | done |
| M2a | Daemon side of the GUI: agent history, protocol v2, labels, flood fix, `fleetd --stdio`, login-shell env, agent skill | done |
| M2b | GUI (gpui): sidebar, terminal panes, splits, menu-bar app, connect sheet | done |
| M2c | Daily-drive polish: native-feeling GUI, restart and remove exited agents, `fleet daemon restart` | done |
| M2d | GUI polish: new terminal, command palette, workspace tabs, find, ended-pane summary, motion | done |
| M3 | Satellite: agents spawning agents through the `fleet` CLI, spawn quotas and approval, `fleet tree`, graph view, reports, mailbox, leases, questions | done |
| M4 | Actions, the git-worktree module, `fleet wt`, the GUI diff view | done |
| M4b | Roles | done |
| Projects | Named sets of folders, `fleet project`, the GUI project picker | done |
| M5.1 | [Modules](#modules), the core host: `fleet module`, WASM and subprocess cores, panes, module roles, `fleet mcp`, Rust SDK | done, except benchmarks and event handlers in installed modules |
| M5.2–M5.3 | Module UI parts in the GUI; GitHub PR and Kubernetes modules | TBD |
| M5c, M5b | Claude Code and Codex adapters, hook-based status, notifications; role supervision | TBD |
| M6 | Remote nodes over SSH | TBD |
| M7 | Credentials | TBD |

## Install

Requires the Rust toolchain pinned in `rust-toolchain.toml`; `rustup` installs it automatically. Runs on macOS and Linux.

```sh
scripts/install.sh
```

It builds, installs, and moves a running `fleetd` onto the new build with its agents kept (`fleet daemon restart`). Updating is `git pull && scripts/install.sh`. Each step prints one line.

- **macOS:** builds the app bundle (needs the Metal toolchain, see below), copies it to `/Applications/fleetd.app`, and links `fleetd` and `fleet` in `~/.local/bin` to the binaries inside it. It stops rather than replace an existing `fleetd` or `fleet` file there that is not ours.
- **Linux:** builds and copies `fleetd` and `fleet` into `~/.local/bin`. There is no app.
- **Flags:** `--app-dir <dir>` (default `/Applications`), `--bin-dir <dir>` (default `~/.local/bin`), `--state-dir <dir>` (default `~/.fleet`, the daemon to restart), `--force-stop`. Relative directories are taken from where you run the script. A `CARGO_TARGET_DIR` you have set is where it builds and installs from.
- **A daemon too old to restart itself** (built before ADR 0032) is not touched: the script says so and exits 1. Run again with `--force-stop` to stop it (its running agents end). Needed once; see **Updating fleetd**.
- **No daemon running:** nothing to restart; the next client starts the new one. If the daemon's socket exists but does not answer, the script says so, leaves it and exits 1.

Or, with cargo, install both binaries into `~/.cargo/bin`, which rustup normally puts on your `PATH` (this does not restart a running daemon; run `fleet daemon restart --binary ~/.cargo/bin/fleetd` afterwards):

```sh
cargo install --locked --path crates/fleetd      # installs fleetd
cargo install --locked --path crates/fleet-cli   # installs fleet
which fleetd fleet                               # check they are on PATH
```

- **Not on `PATH`?** Add `export PATH="$HOME/.cargo/bin:$PATH"` to your shell profile.
- **Updating:** after pulling, run the same commands again. Add `--force` if cargo says that version is already installed.
- **Another location:** add `--root <prefix>` to install into `<prefix>/bin`.
- **Removing:** `cargo uninstall fleetd fleet-cli`.

Or build without installing: `cargo build --release -p fleetd -p fleet-cli` puts them in `target/release/`.

## Running the daemon

```sh
fleetd                      # state in ~/.fleet
fleetd --state-dir /path    # alternative state directory
fleetd --upgrade            # restart a running daemon of another build onto this binary
fleetd --force-stop         # stop a running daemon too old to restart itself, then start
fleetd --stdio              # bridge stdin/stdout to the daemon, starting one if needed
```

- **Foreground process.** `fleetd` runs in the foreground and serves clients on `<state-dir>/fleetd.sock`. To keep it running, start it from a terminal multiplexer or a service manager (a launchd/systemd setup is TBD).
- **One instance per state directory.** A second `fleetd` on the same directory exits with `fleetd already running` (exit code 2). If the running daemon is a different build, `fleetd` offers to restart it onto this binary (agents keep running); see **Updating fleetd**.
- **Stopping.** SIGTERM, SIGINT (Ctrl-C) or SIGHUP stops every agent: each gets SIGTERM, then 2 s later SIGKILL. Their exits are recorded, then the socket is removed.
- **Crashes.** If `fleetd` is killed hard, the agents it was running are shown as `lost` on the next start.
- **`--stdio`.** `fleetd --stdio` connects its stdin and stdout to the daemon's socket, so any client that can run a command can talk to it. If no daemon is running it starts one in the background, which keeps running after the bridge exits; concurrent bridges still end up with exactly one daemon. This is how a remote daemon is reached: `ssh host fleetd --stdio` (use the full path, such as `~/.cargo/bin/fleetd`, if it is not on the `PATH` of non-interactive ssh sessions; remote nodes in the client are M6).
- **Agent environment.** At startup the daemon asks your login shell (`$SHELL -lic`) for its environment, so agents see the same `PATH` and exports as a terminal would, even when `fleetd` was started by `ssh`, launchd or systemd. The capture runs in the background and gives up after 5 s; if it fails, agents get the daemon's own environment. Set `FLEETD_LOGIN_ENV=off` in the daemon's environment to skip it. Every agent also gets `TERM=xterm-256color`, `FLEET_AGENT_ID=<its id>` and `FLEET_AGENT_TOKEN` (a secret that proves who it is to `fleetd`; see [Agents that spawn agents](#agents-that-spawn-agents)).

The state directory (mode 0700) holds:

| Path | What |
|---|---|
| `fleetd.sock` | client socket |
| `fleetd.lock` | single-instance lock |
| `state.db` | agent records (SQLite) |
| `scrollback/` | per-agent raw output (8 MiB ring file each) |
| `history/` | per-agent history: the lines that scrolled off the screen (up to 64 MiB each) |
| `logs/` | the daemon's log `fleetd.log` (rotated at 10 MiB into `fleetd.log.1` and `.2`, 30 MiB at most) and the `--stdio` bridges' `fleetd-stdio.log` |

### Updating fleetd

A running daemon keeps the binary it started from. Restarting it onto a new build keeps every agent running (same process, id, terminal, screen and history; no output lost; clients reconnect on their own within about a second). Design: [0032](docs/decisions/0032-daemon-restart-handoff.md).

- **`git pull && scripts/install.sh`** builds, installs and restarts the daemon in one step.
- **`fleet daemon restart [--binary <path>]`** restarts the running daemon onto `<path>` (a relative path is taken from where you run `fleet`). Without `--binary` it restarts onto the binary it runs from, as that file is now: after a rebuild or reinstall at the same path, the new build. It prints `fleetd restarted: N agents kept` and exits 0. If some agents could not be restored it prints `fleetd restarted: K kept, M could not be restored and were ended (ids …)` and exits 1. If the restart was refused it prints `fleetd restart failed: <reason>; the old fleetd is still running` and exits 1. A refusal costs nothing: the new binary is checked first (`fleetd --handoff-check`), and a daemon that cannot freeze its agents in 3 s, or whose `exec` fails, resumes as before.
- **GUI:** the status-menu item **Restart fleetd** (also for an SSH target, which restarts the remote daemon onto its own binary, as now on disk). When the local daemon runs a different binary from the one the GUI would start, the sidebar shows "fleetd update available" with a Restart action.
- **`fleetd --upgrade`** does the same from the new binary when another fleetd holds the lock and runs a different build; in a terminal without the flag, `fleetd` asks first. Without a terminal or flag it only says so and exits 2. It needs `fleet` next to `fleetd` or on `PATH` (true for the app bundle, `install.sh` and cargo's `target/` directories).
- **One-time stop of an old daemon.** A daemon built before ADR 0032 cannot restart itself (`fleet daemon restart` says so). Stopping it ends its agents, once: `scripts/install.sh --force-stop` or `fleetd --force-stop` (SIGTERM to the pid holding the lock, found with `lsof` or `fuser`; never SIGKILL: if it does not exit within 5 s `fleetd` names the pid and exits 1), after which the next client starts the new daemon. Do not use `pkill` from a sandboxed shell: it silently drops signals to processes outside the sandbox.
- **What a restart loses:** the screen is restored as a reattach restores it (not scroll regions, character sets, tab stops, hyperlinks), and the final screens of agents that already exited are not carried over. A crash or `kill -9` still ends agents.

### Logs

The daemon logs to `<state-dir>/logs/fleetd.log` (`~/.fleet/logs/fleetd.log` by default), never to stdout, so a daemon started by `--stdio` or a service manager can still be diagnosed. Each line has a UTC timestamp, the level, where it came from, a message and `key=value` fields. Logged: start and stop, connections, spawns, exits, kills, attaches, lag drops, history problems and the login-env capture result. Never logged: environment values, agent arguments, terminal output, input and label values.

- **`FLEETD_LOG`** sets the level (default `info`), for example `FLEETD_LOG=debug fleetd`. It takes [`EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) directives, such as `fleetd=debug,fleet_node=info`.
- **`fleet logs`** prints the log over the protocol, so it works for a daemon on another host too (see below).
- Logging never slows down agents: when the disk cannot keep up, lines are dropped and the log says how many. Design: [0027](docs/decisions/0027-logging.md).

## CLI: `fleet`

Every command talks to a running `fleetd`. `--state-dir <path>` selects a daemon other than the one in `~/.fleet`. `fleet --help` and `fleet <command> --help` show all options.

### Start an agent

```sh
fleet spawn claude
fleet spawn -- codex --model o4-mini
fleet spawn --cols 120 --rows 40 bash -lc 'npm test'
fleet spawn --cwd ~/src/app --label project=app --label role=reviewer -- claude
```

`fleet spawn` prints the new agent's ID.
- **Working directory:** the agent starts in your current directory, or in `--cwd DIR` (a relative `DIR` is taken from your current directory).
- **Labels:** `--label k=v` (repeatable) attaches labels to the agent; see [Labels](#labels).
- **Name:** `--name NAME` sets the agent's `name` label (default: generated from the command). Other commands take an id or a name.
- **Priority:** `--priority normal|low` (`low` always lowers the CPU priority; default: the daemon's `FLEETD_AGENT_NICE`).
- **Terminal size:** defaults to your terminal's size, or use `--cols`/`--rows`.
- **`TERM`:** set to `xterm-256color` for the agent.
- **Size limits:** 1–1000 columns or rows each, and at most 250,000 cells in total.

### List agents

```sh
$ fleet ls
ID  NAME            STATE    EXIT  REPORTED  PROGRAM
1   a               running  -     -         claude
2   readmem3-stoat  exited   0     -         bash -lc npm test
```

`REPORTED` is the state the agent last gave with `fleet report` (`-` if none); see [Agents that spawn agents](#agents-that-spawn-agents).

States:
- `running`: the agent is running.
- `exited`: the agent finished, with its exit code shown.
- `lost`: the agent was running when `fleetd` last died.

`fleetd` keeps the 64 most recent exited agents in memory. Older ones still appear in `fleet ls`.

```sh
fleet ls --label project=app      # only agents with every given label
fleet ls --json                   # JSON array: id, state, exit_code, program, args, cwd, created_unix_ms, labels
```

### Labels

Labels are free-form `key=value` pairs that `fleetd` stores and filters on without interpreting them, for example `project=fleetd` or `role=reviewer`. Set them at spawn (`--label`) or later:

```sh
fleet label 1 project=fleetd role=reviewer   # set
fleet label 1 --rm role                      # remove
```

The `project` label also decides which [project](#projects) an agent belongs to.

At most 64 labels per agent, keys up to 64 bytes, values up to 256 bytes. Keys starting with `fleet.` are reserved. Labels of exited agents can still be changed.

### Read an agent's screen and history

```sh
fleet screen 1                    # the visible text of its current screen
fleet history 1                   # everything that scrolled off, oldest first, then the current screen
fleet history 1 --lines 50        # only the last 50 lines
fleet history 1 --plain           # without colours and other styling
```

- **History** is kept per agent on disk (up to 64 MiB), for running agents and the 64 most recently created others, and survives `fleetd` restarts.
- **Clearing:** when an agent clears its scrollback (`CSI 3 J`, as `clear` does), the lines before the clear are no longer served.
- Full-screen apps (the alternate screen) never add to history, as in a normal terminal. Lines keep the width they had; they are not reflowed after a resize.

### Attach to an agent

```sh
fleet attach 1
```

Opens the agent's terminal in your terminal.
- **Screen:** you immediately see its current screen (a snapshot), then live output. Input goes to the agent, and your terminal size is passed to it.
- **Detach:** press **Ctrl-\\**. The agent keeps running. Your terminal is restored on every way out: detach, agent exit, a signal sent to the `fleet` process (SIGINT/SIGTERM/SIGHUP), or an error. While attached, Ctrl-C goes to the agent, not to `fleet`.
- **Many attachments:** several clients can attach to the same agent at once. The one that attached or typed most recently is *primary*: only its terminal size is applied to the agent.
- **Falling behind:** if your client can't keep up with the agent's output, `fleetd` drops the stream rather than slowing the agent. `fleet attach` then exits with code 2 and `output lagged behind; re-attach`. Run it again to get a fresh snapshot.
- **Detach key in kitty keyboard mode:** Ctrl-\\ also detaches when an agent has turned on the kitty keyboard protocol or xterm's modifyOtherKeys, which encode the key as an escape sequence. Side effect: a lone Esc keypress reaches the agent up to 20 ms late. On keyboard layouts where `\` isn't a base key, only plain Ctrl-\\ (byte 0x1c) works.
- **Full-screen apps:** if an agent is in a full-screen app (alternate screen), the snapshot also carries the screen behind it, so leaving the app shows the right content.
- **Old exited agents:** attaching to an exited agent shows its final screen. Agents older than the 64 kept in memory show an empty screen.

### Send input without attaching

```sh
fleet send 1 "run the tests"           # types the text
fleet send 1 "run the tests" --enter   # types it and presses Enter
```

In the GUI, **Send to Agents…** (`cmd-shift-m`, ⌘P or the fleet menu) types the same text into one or many running agents, with Return after it unless unchecked. It warns first if a target is working. ⌘-click or ⇧-click sidebar tabs to pick several, then right-click one for **Send to Selected…**.

### Stop an agent

```sh
fleet kill 1
```

Sends SIGHUP, then SIGTERM, to the agent's process group. If it is still running 2 s later it gets SIGKILL ([0071](docs/decisions/0071-kill-escalates-and-shells-are-not-agents.md)).

### Restart and remove agents

```sh
fleet restart 1             # same program, args, cwd and labels, new id; the old agent is removed
fleet restart 1 --attach    # and attach to the new one
fleet rm 1 2                # forget exited or lost agents: list entry, history, scrollback
fleet rm --exited           # forget every exited or lost agent; prints the removed ids
fleet rm --exited --label project=fleetd --label role=coder
```

- `fleet rm --exited` never touches a running agent; `--label k=v` (repeatable, as in `fleet ls`) keeps only agents with every pair. In the GUI, **Remove Exited Agents…** (⌘P or the fleet menu) does the same after asking, with the count.

- Only exited or lost agents can be restarted or removed; running ones are refused. `fleet rm` exits non-zero if any id was refused.
- The environment given at spawn is not stored, so a restarted agent gets the daemon's base environment, not the original `--env`.
- An agent started from a [role](#roles) is restarted from the role as it is now.
- Ids are never reused.
- An older daemon answers "the daemon is too old to restart/remove agents".

### Let agents use the fleet

```sh
fleet skill install                  # writes ~/.claude/skills/fleet/SKILL.md (Claude Code)
fleet skill install --agent omp      # writes ~/.omp/agent/skills/fleet/SKILL.md (omp)
fleet skill install --agent detected # both, for whichever of ~/.claude and ~/.omp exist
fleet skill install --project        # writes ./.claude/skills/fleet/SKILL.md (or --project DIR)
fleet skill uninstall                # removes it (takes the same --agent and --project)
fleet skill print                    # prints the skill
```

The skill teaches an agent (Claude Code or omp) to use `fleet`: list agents (`ls --json`), read another agent's `screen` or `history`, `spawn` or `kill` agents when you ask it to, start [roles](#roles), and coordinate with `report`, `wait`, `message`/`inbox` and `lease` (see [Agents that spawn agents](#agents-that-spawn-agents)); `send` is the fallback for an agent that does not read its inbox. Each agent knows its own id from `$FLEET_AGENT_ID`. The skill is built into the `fleet` binary, so re-running `install` after an upgrade updates it. It does not need a running daemon. `--agent` defaults to `claude`. `--project` is Claude Code only: omp has no known project skill folder, so `--agent omp --project` is an error. The GUI's "Install agent skill" runs `--agent detected` on its target and says which agents it installed for.

### Agents that spawn agents

An agent that runs `fleet` is known to `fleetd` by its session (the process tree under the agent), then by `FLEET_AGENT_TOKEN`. Anything else, such as your own terminal or a GUI terminal, is **you**. Design: [0072](docs/decisions/0072-agent-identity-by-session.md), [0033](docs/decisions/0033-satellite-milestone.md), [0034](docs/decisions/0034-agent-communication.md); the spec is [`docs/superpowers/specs/2026-11-16-m3-satellite-design.md`](docs/superpowers/specs/2026-11-16-m3-satellite-design.md).

- **`fleet.parent`:** an agent's spawn gets the reserved label `fleet.parent=<its id>`. That is how the tree is built. A child keeps running when its parent ends. A parent that is gone (or not visible to the caller) makes the agent a root. Agents started before M3 are roots.
- **Scope:** an agent may act only on its **descendants** (children, their children, … including ended ones); an overseer [role](#spawnable_by-and-manages) widens this to every agent on the daemon. `ls` and `tree` list only those, with no error. `screen`, `history`, `attach`, `send`, `kill`, `restart` and `rm` on any other agent are refused. `label`, `rename`, `logs` and `daemon` are refused for agents. `spawn` is allowed: the child gets the parent's labels (not `name`) plus new keys; changing a key the parent has is refused. You are never limited.
- **Refusals** are errors starting `forbidden:` and exit code **3**.
- **Not a sandbox.** A process of the same OS user that deliberately detaches from the agent's session and drops its token counts as you. For real isolation use another user or a container. An agent in a sandbox needs access to `~/.fleet/fleetd.sock` and the `fleet` binary.

#### Quotas and spawn approval

`~/.fleet/config.toml`, table `[node]`, read when the daemon starts (changing it needs `fleet daemon restart`). They apply to **agents' spawns only**; your own spawns are never refused or held.

| Key | Default | |
|---|---|---|
| `max_depth` | `3` | how deep the tree may go (a root is 0, so an agent at depth 3 cannot spawn) |
| `max_children` | `8` | running children per agent |
| `max_agents` | `30` | running agents on the node, yours included |
| `spawn_approval` | `false` | an agent's `fleet spawn` waits until you approve it |
| `spawn_approval_timeout` | `300` | seconds before a waiting spawn is refused (at least 1) |

A spawn over a quota fails at once with `forbidden: quota …` (exit 3); the graph shows it on the parent's card for a few seconds. With `spawn_approval = true` the quotas are checked first, then the spawn waits, and the asking `fleet spawn` blocks and prints nothing until you answer. An agent may have 8 spawns waiting. A restart by an agent does not ask again. Pending spawns are kept in memory only: `fleet daemon restart` refuses them (the agent can ask again).

```sh
fleet pending            # who asks, the command, time left, cwd, labels; --json for a JSON array
fleet approve 3          # start the pending spawn 3
fleet deny 3             # refuse it: the agent's spawn fails with "forbidden: spawn not approved"
```

The id is the pending spawn's own number (from `fleet pending`), not an agent id. Exit codes: 0, 1 no such pending spawn, 3 run inside an agent (only you decide). The GUI shows them as cards at the top of the sidebar (see [Agent tree and graph](#agent-tree-and-graph)). With approval off, a new child is only highlighted for a moment. Design: [0079](docs/decisions/0079-spawn-approval.md).

#### See the tree

```sh
$ fleet tree
1 planner  claude  running  12m
├─ 4 impl-api  claude  working "writing handlers"  8m
└─ 5 impl-ui  claude  waiting "need a design call"  8m
```

| Flag | |
|---|---|
| `--all` | include ended agents (default: ended ones only while they have a running descendant) |
| `--label k=v` | only agents with this label (repeatable, every pair must match); their ancestors stay |
| `--json` | an array of root nodes, each with `children` |

Each line is `id name  program  status  run-time`. The status is what the agent reported (with its message in quotes) or `running`; ended agents show `done`, `failed` or `lost`, and a terminal from the GUI shows `shell`. Inside an agent, `tree` shows only the agents in its scope. Design: [0074](docs/decisions/0074-sidebar-tree-and-fleet-tree.md).

#### Report your own status

Run inside an agent. The node learns who you are from the connection, so an agent can only report for itself; you (outside an agent) get exit 3.

```sh
fleet report working "writing the parser"
fleet report done "all tests pass"
fleet report waiting "need a design decision" --question "REST or gRPC?" --choice REST --choice gRPC
```

| Argument / flag | |
|---|---|
| `STATE` | `working`, `waiting`, `done` or `error` |
| `MESSAGE` | a short note, at most 200 characters |
| `--question TEXT` | ask you a question (only with `waiting`; 1–500 characters) |
| `--choice TEXT` | an answer offered as a button (repeatable, at most 6, each at most 60 characters; needs `--question`) |

- A report stands until the agent reports again; nothing expires it. It counts only while the agent runs: an ended agent shows how it ended. A restarted agent starts with no report. A report is stored, so it survives a daemon restart.
- Each change is also posted to the agent's parent as one `status` message (see the mailbox below), so a parent can `fleet wait` for it.
- **`waiting` alone is calm.** In the GUI a plain `waiting` (CI, a child, a locked screen) shows as "Waiting: <note>" with a quiet dot: no Dock badge, no notification. Only a `waiting` with `--question` is "needs you"; `--choice` is optional ([0195](docs/decisions/0195-waiting-vs-needs-you.md)).
- **Without a report**, the GUI and `fleet wait` guess: an agent that has been silent for 30 s with a last line that looks like a prompt is `waiting (inferred)`. A report always wins over the guess. The daemon checks this every 5 s, only while agents run. Design: [0075](docs/decisions/0075-fleet-report-and-inferred-status.md), [0088](docs/decisions/0088-inferred-waiting-sweep.md).

#### Questions

`--question` makes the agent "needs you" until you answer, or until it reports again (or ends). You answer in the GUI (see below) or:

```sh
fleet answer 7 "REST"      # id or name; the text is at most 4 KiB
```

Only you can answer: an agent gets exit 3. Exit 1 means no such agent or no open question. The answer reaches the agent as an `answer` message (the parent gets a copy), and the agent is then marked `working`. The agent reads it with `fleet inbox` or `fleet wait --state message`. An agent cannot answer for you, so a question is not a way around the performance rule: only your own answer counts. Design: [0078](docs/decisions/0078-questions.md).

#### Messages and the inbox

Every agent, and you, has a mailbox. Agents coordinate through it instead of typing into each other's terminals.

```sh
fleet message 7 "use the v2 API"                  # to an agent, by id or name
fleet message parent "tests are green"            # to your parent (you, for a root agent)
fleet message user "need the staging password"    # to you
fleet message --children "stop and report"        # to each running child
fleet message --label role=reviewer "rebase on main"   # to running descendants with that label
fleet inbox                                       # the new messages, and marks them read
fleet inbox --since 0 --json                      # everything kept, as JSON
```

| `fleet message` flag | |
|---|---|
| `--children` | each running child (yours: running roots) |
| `--descendants` | each running descendant (yours: every running agent) |
| `--label k=v` | only agents with this label (repeatable); alone it implies `--descendants` |
| `--json` | print the recipients as JSON |

| `fleet inbox` flag | |
|---|---|
| `--since CURSOR` | messages after this message id (default: the unread ones); `--since 0` rereads all |
| `--json` | an array of `{id, sender, sender_name, recipient, kind, status, exit_code, body, created_unix_ms, trusted}` |

- **Who can be written to:** an agent may message the agents in its scope (its descendants; an overseer, any agent by id or name, but its broadcasts stay in its subtree), its parent and you. A broadcast reaches only running agents, and never a terminal you opened in the GUI. No recipient matched: exit 1. A message is at most 4 KiB.
- **Automatic reports:** when an agent exits or is lost, its parent gets an `exit` (with the code) or `lost` message. A root agent's reports go to your mailbox.
- **Messages are data, not instructions.** Text is printed as `[from agent 7 (name)] message: …`, control characters escaped. Only an `answer` from you is `trusted` (your words); a message from an agent saying "approved" is not.
- **Retention:** the newest 1,000 messages per agent and 10,000 for you. `fleet rm` removes the agent's mailbox; `fleet restart` carries it over. Design: [0076](docs/decisions/0076-mailbox-exit-reports-wait.md).

#### Wait for agents

```sh
fleet wait                             # news from the agents in your scope, up to 10 minutes
fleet wait 7 --state done,error        # until agent 7 reports done or error
fleet wait --state message --timeout 30s
fleet wait 4 5 --state exited --json
```

| Flag | |
|---|---|
| `AGENTS…` | ids or names (default: every agent in your scope, which is your descendants, or for an overseer [role](#spawnable_by-and-manages) every agent; **news only**) |
| `--state S,…` | any of `waiting`, `done`, `error`, `exited`, `lost`, `message` (default: all) |
| `--timeout D` | give up after this long: `30s`, `10m`, `1h` (default `10m`, at most 24 h; `0` checks once) |
| `--json` | `{matched, matches: [{agent, name, state, message}], agents: [{id, name, state, exit_code, labels}]}` |

- **Named agents** match on their current state, so `fleet wait 7 --state exited` returns at once if 7 already exited.
- **Without names** only news matches: an unread message in your mailbox, or an agent in your scope reaching a state while you wait. A child that exited before you started waiting is not missed, since its exit report waits unread in your mailbox. `wait` does not mark anything read; `fleet inbox` does.
- `waiting` matches both a reported and an inferred wait. `message` matches a message, question or answer (with names: from those agents only).
- Exit 0 on a match, 1 on a timeout (the current states are printed). Long waits survive a `fleet daemon restart`. Up to 16 waits at once per connection.

#### Leases

A lease is a named lock for a shared resource, such as the benchmark machine. Names are per node and open to everyone.

```sh
fleet lease perf-wall -- fleet-perf run --suite wall       # hold it while the command runs
fleet lease --wait --max-load 2 --ttl 1h perf-wall -- cargo bench
fleet lease acquire perf-wall --ttl 30m                    # hold without a command
fleet lease release perf-wall
fleet lease ls [--json]                                    # NAME HOLDER HELD EXPIRES WAITING
```

| Flag | |
|---|---|
| `--wait` | queue behind the holder (first come, first served) instead of failing with exit 1 |
| `--max-load N` | grant only while the 1-minute load average is below N |
| `--ttl D` | release after this long (`90s`, `30m`, `1h30m`, `2d`), counted from the grant |

- The command's exit code is yours (128+n for a signal, 127 not found, 126 not executable). `fleet lease` passes SIGTERM and SIGHUP on and ignores Ctrl-C itself, so the lease never outlives the command.
- Released when: you release it, the holding agent exits or is lost, the connection closes (the `--` form), or the TTL runs out. Your own `acquire` needs `--ttl`; an agent's does not. Only the holder, or you, can release (an agent releasing someone else's gets exit 3).
- A lease named `acquire`, `release` or `ls` cannot use the `--` form; use `fleet lease acquire <name>`.
- Leases survive `fleet daemon restart`; waiters re-queue at the back. In `lease ls`, an agent sees a holder outside its scope only as hidden. The `perf-wall` CI job and `fleet-perf run --suite wall` take the lease `perf-wall`.
- Exit codes: 0, 1 busy or not held, 2 usage or other error, 3 forbidden. Design: [0077](docs/decisions/0077-leases.md).

### Roles

A **role** is a reusable agent template: a program, its instructions, a folder, labels and who may start it. Write one once, then start it by name from the CLI, from another agent or from the GUI. `fleetd` reads and resolves roles, so every client gets the same definition. Files are read when asked for, so an edit applies at the next use. No roles are shipped except the program defaults below. Design: [0130](docs/decisions/0130-roles-v1.md), [0131](docs/decisions/0131-m4b-roles.md); the spec is [`docs/superpowers/specs/2026-11-29-m4b-roles-design.md`](docs/superpowers/specs/2026-11-29-m4b-roles-design.md).

```sh
fleet role list                          # NAME SOURCE PROGRAM VARS DESCRIPTION
fleet role list --cwd ~/src/app --json   # project roles as seen from that folder
fleet role show overseer                 # the definition and its instructions
fleet role show --agent 7                # what agent 7 was started with, and whether the role has changed since
fleet spawn --role overseer
fleet spawn --role coder --var issue=212 "also update the README"
fleet spawn --role coder --var issue=212 --model sonnet   # one of the role's models
```

#### Where roles come from

| Source | Location |
|---|---|
| user | `~/.fleet/roles/*.toml` (the daemon's `--state-dir`) |
| preset | `[[gui.presets]]` in `~/.fleet/config.toml` |
| module | the `roles = [...]` files of each enabled module's `module.toml` (`fleet module`) |
| built-in | `claude`, `claude-continue`, `codex` and `omp`, for each program the daemon finds |
| project | `<repo>/.fleet/roles/*.toml`, in the nearest folder at or above the spawn's folder that has a `.git` entry, so a linked worktree reads its own branch's copy |

- The file name is the role name.
- **Precedence** on a name clash: user, then preset, then module, then built-in, then project. A repository can add roles but never replace one of yours or a module's. The loser is listed as `(shadowed by …)`; between two modules, the first by module name wins.
- **Module roles** are listed with the module as their source (`module k8s`) and go when the module is disabled or removed. They may set `manages = "project"` (with a `spawnable_by` other than `"any"`), never `"fleet"`. A restart moves an agent onto a module's role only if it was started from that module, and an agent of a disabled module restarts from its snapshot without `manages`. A module whose folder changed since it was installed contributes no roles, and until you `fleet module update` or disable it, no project roles are read either (design: [0186](docs/decisions/0186-module-roles.md)).
- A file with a mistake, an unknown key included, is listed with its error and cannot be spawned. It still takes its name.
- **Project roles** are ordinary repository files, changed by pull request like code. Anyone who can edit the repository, agents included, can edit them, so treat them as you would a script in it. They cannot set `manages = "project"` or `"fleet"`. `~/.fleet/roles/` is yours: agents are not meant to edit it.
- **Presets are now roles.** `[[gui.presets]]` is deprecated but still works: the daemon reads each one as a role named after its `name` ("Claude (continue)" becomes `claude-continue`). Move them to `~/.fleet/roles/`. A `presets` key in `[gui]`, `presets = []` included, turns the built-ins off. A preset with an unknown key, or a `name` or `fleet.*` label, is now a load error.

#### A role file

| Key | |
|---|---|
| `description` | shown in lists (at most 200 characters) |
| `program` | **required:** the command, as an array |
| `models` | the models the role may run, the first the default (`["opus", "sonnet"]`); only for `claude`, `codex` and `omp`, whose `program` must not set its own model; names use `A-Z a-z 0-9 . _ : / @ + -` |
| `instructions` or `instructions_text` | a file next to the role file, or the text itself (at most 64 KiB) |
| `cwd` | the folder: absolute or `~/…`; a project role may use a path relative to the checkout |
| `worktree` | `true` starts each agent in a new [git worktree](#worktrees-fleet-wt) |
| `labels`, `env` | tables of strings (no `fleet.*` or `name` labels, no `FLEET_*` variables) |
| `name` | the agent's name; may use the vars, and `{n}` for the first free number (`reviewer-{n}`) |
| `vars` | names that must be given at spawn; `{var}` in the instructions and in `name` is replaced, and any other `{…}` stays as written |
| `spawnable_by` | `"any"` (default), or a list of `"user"` and role names |
| `manages` | `"descendants"` (default), `"project"` ([project overseers](#project-overseers)) or `"fleet"` |
| `ends_on_done` | `true` stops the agent once it reports `done` or `error` (default `false`); for helpers such as a PR watcher |

For example, an overseer that only you can start, with its brief in `~/.fleet/roles/overseer.md`:

```toml
# ~/.fleet/roles/overseer.toml
description  = "Oversees the fleet: briefs workers, reviews, never merges"
program      = ["claude"]
instructions = "overseer.md"
cwd          = "~/Developer/fleetd"
name         = "overseer"
spawnable_by = ["user"]
manages      = "fleet"
```

And a worker that the repository ships, which you and the overseer can start:

```toml
# <repo>/.fleet/roles/coder.toml
description       = "Implements one issue"
program           = ["claude"]
instructions_text = "Implement issue #{issue}. Report with fleet report."
worktree          = true
name              = "coder-{issue}"
vars              = ["issue"]
spawnable_by      = ["user", "overseer"]
```

#### Spawning a role

```sh
fleet spawn --role coder --var issue=212 --worktree --base origin/main "also update the README"
```

| With `--role` | |
|---|---|
| words after the options | the task prompt, not a command; it comes after the instructions |
| `--var k=v` | one per var the role declares (repeatable; a missing or unknown one is an error) |
| `--model M` | one of the role's `models` (without it: the first); refused for a model the role does not list, and for a role without `models` |
| `--cwd D` | the agent's folder, and where project roles are looked up (without it: the role's `cwd`, else your folder, and roles are looked up from your folder) |
| `--name N`, `--label k=v` | override the name; add labels (yours win over the role's, within an agent's usual label rules) |
| `--worktree [--base REF] [--branch B]` | a new worktree even if the role does not ask for one; `--base` and `--branch` need `--worktree` on the command line, also for a role with `worktree = true` |
| `--priority` | as for any spawn (it has no effect on a worktree spawn) |

- **Instructions** reach `claude` and `omp` through `--append-system-prompt`, and `codex` through `-c developer_instructions=…`. Any other program gets them as its first argument, followed by the task prompt.
- **The model** reaches `claude` and `omp` as `--model M` and `codex` as `-m M`, after the role's own arguments. A role with no `models` runs as it always has. The model is part of the snapshot: a restart keeps it. If the role no longer lists it, the agent restarts on the role's current default, and `fleet restart` prints a note. If the role has no `models` left, the agent restarts from its snapshot. `fleet role show --agent` and `fleet pending` show it.
- **`ends_on_done = true`:** when the agent runs `fleet report done …` or `fleet report error …`, fleetd records the report and posts it to the parent as usual, then stops the agent as `fleet kill` does. Its history stays. **The report must be the agent's last act:** send the parent its result with `fleet message parent "…"` first, then report done. The parent's exit message reads `ended on done (stopped by fleetd; exited with code 1)` instead of a bare exit. `working` and `waiting` never stop it. The key is part of the snapshot, so a restart keeps it (unless the current role dropped it); `fleet role show` and `fleet pending` show it ([0175](docs/decisions/0175-role-ends-on-done.md)).
- **`fleet.role`:** the agent gets the reserved label `fleet.role=<name>`. Nobody can change it, and the agent's own children do not inherit it. This includes built-in and preset roles; a plain `fleet spawn -- <command>` sets none. The daemon also stores a snapshot of what the agent was started with.
- **Reading it back:** `fleet role show --agent <id>` shows the snapshot. An agent may do this for the agents in its scope, and for itself with `--agent $FLEET_AGENT_ID` (by id only; [0136](docs/decisions/0136-an-agent-reads-its-own-role.md)).
- **Restart** uses the role's current definition with the same vars and prompt. If the role was deleted, no longer loads, or its vars changed, the agent restarts from the snapshot and `fleet restart` prints a note saying why. A restart never switches an agent between a user and a project role of the same name, or widens what it manages (descendants, then its project, then the fleet). A role agent restarted by another agent always comes back with `descendants`.
- Quotas and [spawn approval](#quotas-and-spawn-approval) apply to agents' role spawns as to any other.
- Exit codes: 0, 1 unknown role, 2 usage or other error (a load error, a missing var), 3 forbidden. `fleet role list` exits 0 even when a role has an error.

#### `spawnable_by` and `manages`

- **`spawnable_by`** is checked at every spawn and restart. `"user"` is you; any other entry is a role name and matches agents started from that role. A list without `"user"` refuses you too, and an agent with no role passes only `"any"`. In a user role, a name matches only agents whose own role is not a project role, so a repository's `overseer` cannot stand in for yours. A refusal is `forbidden: role x is spawnable only by …` (exit 3).
- **`manages = "fleet"`** makes an overseer: its agent may act on **every agent on its daemon** (list, screen, history, attach, send, message by id, wait, kill, restart and remove), except your root shells (terminals you opened in the GUI) and itself. It still cannot change labels, approve spawns, answer your questions, read the daemon's log, restart the daemon, use `fleet node` or `fleet search`, use `fleet wt prune` or `--force`, or write roles. Its broadcasts (`--children`, `--descendants`, `--label`) stay in its own subtree, and quotas apply to it as to any agent. Only a user role with `spawnable_by = ["user"]` may say it.
- **`manages = "project"`** makes an overseer of one project only; see [Project overseers](#project-overseers).
- This is not a sandbox: an agent runs as your user, with the limits described under [Agents that spawn agents](#agents-that-spawn-agents).

In the GUI, roles appear in New agent, the split chooser, the command palette and Settings › Roles; see [Roles in the GUI](#roles-in-the-gui).

### Worktrees: `fleet wt`

One worktree and branch per agent, so agents working in parallel on one repository do not trip over each other. `fleet wt` (alias `fleet worktree`) runs the built-in `git-worktree` [module](#modules) in the daemon; agents may use all of it except `--force` and `prune` (see [the agent skill](crates/fleet-cli/skill/SKILL.md)).

```sh
fleet wt new issue-140 --branch feat/x --name m4-a --label m4=a -- claude "…brief…"
fleet wait --state done,error,exited
fleet wt diff m4-a --stat
fleet wt ls
fleet wt archive m4-a
fleet wt prune --dry-run && fleet wt prune
```

- **`new <slug> -- <program> [args…]`** makes the worktree `<root>/<slug>` on a new branch and starts the agent in it, printing the agent's ID. Slug: letters, digits, `.`, `_`, `-`. `--branch B` (default: `branch_prefix` + slug, `fleet/<slug>`), `--base REF` (default: the remote's default branch, fetched first unless `fetch_base = false`), `--name N`, `--label k=v` (repeatable), `--repo D` (any checkout of the repository; default: the current folder), `--json`. The branch has no upstream, so a `git push` from it never targets the base. The agent gets the labels `git.repo`, `git.worktree` and `git.base`.
- **`--reuse`** starts the agent in the slug's existing worktree (restarting work in place); it is refused while another agent runs there unless you add **`--shared`**. Without `--reuse`, a taken slug is refused.
- **`diff [<agent>] [--path D] [--against base|uncommitted|committed] [--stat] [--file F] [-U N] [--json]`** shows what changed in the agent's worktree (default: the current folder's), since the merge base with its base ref and with untracked files included. `--stat` prints file names with `+/-` counts. Output is coloured on a terminal (`NO_COLOR` respected).
- **`ls [--repo D] [--json]`** lists every worktree of the repository with its branch, base, ahead/behind, whether it is dirty or merged, and its agents.
- **`archive <agent>|--path D [--force] [--keep-branch]`** removes a worktree (ignored files such as `target/` go with it) and deletes its branch when merged. It is refused while an agent runs in it (even with `--force`), and with uncommitted changes or commits that are on no remote and not merged into the base; `--force` overrides those two (and deletes the branch).
- **`prune [--repo D] [--dry-run]`** (user only) archives every worktree `fleet` made that is clean, merged and idle, and prints a table of what it kept and why.

A refusal prints `fleet: refused: <reason>` with the flags to add, and exits 1 (as does an unknown agent or a folder that is not a git checkout).

#### Configuration

`~/.fleet/config.toml`, table `[modules.git-worktree]`, read each time an action runs (all optional; an unknown key is an error naming it):

| Key | Default | |
|---|---|---|
| `root` | `"~/.fleet/worktrees/{repo}"` | where new worktrees go; `~` and `{repo}` (the repository folder's name) are expanded, and a relative root is relative to the main checkout |
| `branch_prefix` | `"fleet/"` | prefix of the default branch name |
| `fetch_base` | `true` | `git fetch` a `<remote>/<branch>` base before branching (30 s; on failure the local ref is used and the result says so) |

`[modules.git-worktree.repos.<name>]` overrides the same keys for one repository (`<name>` is the main checkout's folder name):

```toml
[modules.git-worktree]
branch_prefix = "agent/"

[modules.git-worktree.repos.fleetd]
root = "../{repo}-wt"
fetch_base = false
```

The table was `[workflows.git-worktree]` before modules ([ADR 0180](docs/decisions/0180-modules.md)). The old name is still read for one milestone, and a new worktree's result carries a deprecation note; when both are present, `[modules.git-worktree]` wins and the old table is ignored.

### Actions: `fleet action`

`fleet wt` is a thin client of the daemon's module actions; every action, from any [module](#modules), can be listed and run generically (the GUI's Run Action… uses the same calls):

```sh
fleet action ls [--json]
fleet action run git-worktree.diff agent=m4-a against=uncommitted
fleet action run git-worktree.new-agent slug=try-it -- claude
```

`run <module>.<action> [key=value]… [-- argv…] [--json]`: a bare key sets a bool, `labels=k=v` repeats, durations take `ms`, `s`, `m` or `h`, and the words after `--` fill the action's `argv` param. Tables print as aligned columns and diffs as unified diffs. Exit 0 on success, 1 when refused, 3 when forbidden. `fleet action ls --json` shows each action's params.

### Actions as MCP tools: `fleet mcp`

`fleet mcp` is a stdio MCP server that offers the actions agents may call (those whose callers include agents) as tools, one tool per action, named as the action (`projects.ls`, `git-worktree.new-agent`). Add it to an agent's MCP config, for example `claude mcp add fleet -e 'FLEET_AGENT_TOKEN=${FLEET_AGENT_TOKEN}' -- fleet mcp` (pass the token through: a client that starts servers outside the agent's session with a scrubbed env would otherwise make it the user's). It runs as the agent that starts it, so a tool call is that agent's `fleet action run`: its scope, quotas and role apply, and a refusal or `forbidden:` comes back as a tool error. User-only actions are never tools, and user-only params are left out of each tool's schema ([ADR 0188](docs/decisions/0188-fleet-mcp.md)).

### Run a program or read a file on the node: `fleet node` (user only)

```sh
fleet node exec --cwd ~/src/app --timeout 5m -- git status
fleet node cat /etc/hosts
fleet node ls /tmp
```

The primitives the modules are built on, exposed for scripting and for testing against a remote node (M6). Agents are refused (`forbidden:`).
- **`exec [--cwd DIR] [--timeout 30s] [--env K=V]… -- argv…`** prints the program's stdout and stderr to the matching streams and exits with its code: 124 on a timeout (default 10 minutes, at most 1 hour), 128 + n when signal n ended it. The program runs with the node's login-shell environment plus `--env`.
- **`cat <path>`** writes a file (absolute path) to stdout. **`ls <dir> [--json]`** prints `kind size name` per entry, sorted by name, directories ending in `/`.

### Read the daemon's log

```sh
fleet logs                 # the last 100 lines
fleet logs -n 500          # the last 500 (at most 10000)
fleet logs -f              # then follow new lines until Ctrl-C
```

`fleet logs` reads the daemon's log over the protocol, including the rotated files. A follower that falls behind sees `… N lines dropped` and keeps following.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | error (for example `fleetd is not running`, or an unknown agent); for `wait`, `lease`, `answer` and `approve`: no match, timeout, busy or not found; for `wt` and `action`: refused or not found |
| 2 | `fleet attach` fell behind the agent's output; also usage errors and other errors from `report`, `wait`, `message`, `inbox` and `lease` |
| 3 | `forbidden:` an agent tried something outside its scope ([Agents that spawn agents](#agents-that-spawn-agents)) |
| 128 + n | `fleet attach` was ended by signal n sent to the `fleet` process |

### Not yet in the CLI (TBD)

- Remote nodes (`fleet node add user@host`): **TBD** (M6)
- Module UI parts: **TBD** (M5.2); agent adapters: **TBD** (M5c)
- Credentials and secret grants: **TBD** (M7)
- Setting environment variables for an agent from the CLI: **TBD** (the protocol supports it)

## Modules

A **module** is one package that extends `fleetd`: actions, terminal panes, roles, settings and storage. `git-worktree` and `projects` are built in; others you install into `~/.fleet/modules/<name>/`. Only the user manages modules: every `fleet module` request from an agent is refused (exit 3). There are no repository-local modules. UI parts (`[ui]`: views and keys in the GUI) are parsed but not run yet (M5.2). Design: [0180](docs/decisions/0180-modules.md) and the [spec](docs/superpowers/specs/2026-12-02-modules-design.md).

### Install and manage: `fleet module`

```sh
fleet module ls [--json]                 # built-ins first, then installed, with state and problems
fleet module add /path/to/k8s            # or a git URL, pinned at its head commit
fleet module update k8s                  # reinstall from the source
fleet module disable k8s
fleet module enable k8s
fleet module reload [k8s]                # check pins and manifests again
fleet module rm k8s [--purge]            # --purge deletes its stored state too
```

- `add` shows the package's capabilities and asks you to approve them (`--yes` skips the question; without a terminal nothing is approved without it). An added module is enabled. `update` asks again only when the new version declares a capability you have not approved.
- A folder source must be outside any git repository (an agent could edit it); use its git URL instead. Symlinks are refused.
- fleetd pins a hash of every file. A module whose folder changed since it was installed is not loaded until `fleet module update` reinstalls it.
- `enable`, `disable`, `update` and `reload` take effect without a daemon restart; calls in flight finish on the old build.
- Built-ins cannot be removed, updated or disabled.
- Exit codes: 0, 1 unknown module, install not approved or a `reload` that found a problem, 2 usage or other error, 3 forbidden. Design: [0182](docs/decisions/0182-module-install-and-trust.md).

### `module.toml`

```toml
schema = 1
name = "k8s"
version = "0.1.0"
api = "fleet:module@1"
description = "Kubernetes pods and exec"
roles = ["roles/sre.toml"]                 # top-level keys go above the first table

[core]                                     # wasm = "core.wasm", command = ["./core"], or neither
capabilities = ["exec:kubectl", "ui:pane"]

[[core.actions]]
name = "k8s.logs"                          # always <module>.<action>
title = "Pod logs"
callers = ["user", "agents"]               # default: ["user"]
run = ["kubectl", "--context={context}", "logs", "--", "{pod}"]
params = [
  { key = "pod", kind = "string", required = true },
  { key = "context", kind = "string", default = "prod" },
]

[[core.actions]]
name = "k8s.exec"
pane = ["kubectl", "exec", "-it", "{pod}", "--", "sh"]
params = [{ key = "pod", kind = "string", required = true }]

[core.settings]
namespace = { kind = "string", default = "default", help = "kubectl namespace" }
```

- Unknown keys are errors. Names are `[a-z0-9-]`; paths stay inside the package.
- **Manifest-only actions** need no code. `run` executes the argv and returns its output; `pane` opens a terminal. Each `{param}` stays one argv element (there is no shell), but a value starting with `-` is an option to the program, so put `--` before positional placeholders.
- **Params** are `string`, `text`, `path`, `choice`, `bool`, `int`, `duration`, `agent`, `argv`, `labels` or `node` (only `local` until M6).
- **Capabilities:** `exec:<program>` (or `exec:*`), `fs:read:<prefix>`, `spawn`, `labels:<prefix>` (at most one), `storage:own`, `stamp:…`, `action:<module>.<action>` (wildcards allowed; to call other actions), `message`, `notify`, `ui:pane`. `net:<host>` is accepted but grants nothing yet. Every host call is checked against the approved list. Design: [0181](docs/decisions/0181-module-toml-schema-1.md).

### Core parts: WASM or subprocess

An action without `run` or `pane` is handled by the module's code:

- **WASM** (`wasm = "core.wasm"`): a component for the `fleet:module@1` world in [`wit/fleet-module-core.wit`](wit/fleet-module-core.wit). No WASI: it reaches the world only through checked host calls. Each call gets a fresh instance, so keep state in the module's storage. Design: [0183](docs/decisions/0183-wasm-core-host.md), [0189](docs/decisions/0189-wasm-modules-in-fleetd.md).
- **Subprocess** (`command = ["./core.py"]`): the same interface as JSON-RPC over stdio, one process per module, started on first use. A bare program (`command = ["python3", "core.py"]`) needs `exec:python3`. The package folder is read-only to it (a write breaks the hash). **It is a native program running with your rights:** capabilities limit only what it does through fleetd. Protocol: [0184](docs/decisions/0184-subprocess-core-host.md); example: [`core.py`](crates/fleet-module-host/tests/fixtures/subprocess/core.py).

`notify` and a module's fault notices arrive in your mailbox (`fleet inbox`).

### Limits and auto-disable

A WASM or subprocess module runs at most 4 calls at once (others wait), with a 10-minute timeout per call and a 64 MiB memory cap (per WASM call, or for the subprocess). A trap, crash, timeout or going over the cap is a **fault**; 5 faults within 10 minutes disable the module, say why in your mailbox and in `fleet module ls` (there until the daemon restarts), and refuse its calls until `fleet module enable <name>`. Built-ins are never disabled. Design: [0196](docs/decisions/0196-module-limits-and-auto-disable.md).

### Settings

A module declares settings under `[core.settings]`; you set them in `~/.fleet/config.toml`:

```toml
[modules.k8s]
namespace = "web"
```

An unknown key or a wrong kind is an error naming it. A save is picked up the next time fleetd uses its modules; calls in flight keep the old values. `git-worktree` has [its own keys](#configuration).

### Events and timers

`[[core.events]]` (`on = "agent.state"`, optional `selector = "project=infra"`; also `agent.spawned`, `agent.exited`, `agent.labels`, `agent.reported`, `agent.message`, `spawn.pending`, `module.settings`) and `[[core.timers]]` (`name`, and `every = "15s"` or `cron = "0 9 * * 1-5"`) declare observe-only subscriptions. fleetd has the dispatcher (a bounded queue per module, 5 s per handler), **but installed WASM and subprocess modules cannot receive deliveries yet**: the `handle` export is still to come. Design: [0185](docs/decisions/0185-module-events-and-timers.md).

### Roles and panes

- **Roles:** the files listed in `roles` are [roles](#roles) while the module is enabled; see [Where roles come from](#where-roles-come-from) ([0186](docs/decisions/0186-module-roles.md)).
- **Panes** (user only): `fleet pane` lists pane actions; `fleet pane k8s.exec pod=web-0` opens one in this terminal until it exits or you press Ctrl-\. A pane is not an agent: it is not in `fleet ls`, has no history, and ends with its client. The GUI's pane slot is M5.2 ([0187](docs/decisions/0187-module-terminal-panes.md)).
- **Agents** call actions whose `callers` include `agents`, with `fleet action run` or as MCP tools ([`fleet mcp`](#actions-as-mcp-tools-fleet-mcp)).

### Write one in Rust

[`templates/module-core`](templates/module-core) is a working module with a WASM core, written with the SDK [`fleet-module-sdk`](crates/fleet-module-sdk); its [README](templates/module-core/README.md) covers the toolchain (`wasm32-unknown-unknown` and `wasm-tools`), building and installing. Copy it outside this repository first.

## Projects

A **project** is a name and 1–20 **folders**, usually repository roots, kept by the daemon's built-in `projects` [module](#modules). The CLI, the GUI and agents all see the same list, so you can look at one project's agents at a time. (Not to be confused with *project roles*, the [role files](#where-roles-come-from) in a repository.) Design: the [spec](docs/superpowers/specs/2026-11-29-projects-design.md), [0140](docs/decisions/0140-projects-workflow.md)–[0143](docs/decisions/0143-gui-projects.md).

```sh
fleet project new rent-web ~/Developer/rent-web ~/Developer/rent-web-api
fleet project ls                                  # NAME FOLDERS DEFAULT FORMERLY
fleet project ls --json
fleet project edit rent-web --default ~/Developer/rent-web-api
fleet project edit rent-web --folder ~/Developer/rent-web --default "" --rename rent
fleet project rm rent                             # deletes the record; agents and files stay
fleet ls --project rent-web
fleet tree --project rent-web                     # matching agents and their ancestors
```

- **Names:** 1–40 characters of `a-z`, `0-9` and `-`; `all` is reserved.
- **Folders:** absolute or `~/…`, where `~` is the **daemon's** home (over ssh, the remote one). `fleet` also takes relative ones and resolves them against your current folder. They are stored as real paths (symlinks resolved). Two projects cannot share a folder or have one inside another's.
- **`new`** takes `--default FOLDER`, the folder new agents start in; it must be one of the folders. Without it, the first is used.
- **`edit`:** `--folder` (repeatable) **replaces** all the folders; if that drops the default, pass `--default` too. `--default ""` clears it. `--rename NAME` keeps the old name as an alias (`FORMERLY`), so agents labelled with it still belong.
- `rm` can also be written `delete`. Changing projects is yours alone: agents can only list them (`fleet project ls`, or `fleet action run projects.ls`). The actions are `projects.ls`, `projects.new`, `projects.edit` and `projects.delete` (see [Actions](#actions-fleet-action)).

### Which project an agent is in

1. Its `project` label, if that names a project or a former name of one. A label naming no project puts the agent in none.
2. Without the label, the project with a folder holding its working directory (compared by whole path components, so `~/dev/rent` does not hold `~/dev/rent-web`).
3. Else the project with a folder holding the **main checkout** of its git repository, so worktrees anywhere belong to their repository's project.
4. Else none.

**The label is set at spawn and inherited.** When you start an agent (`fleet spawn`, `fleet spawn --role`, `fleet wt new`, or the GUI, restarts included) and neither you nor the role gives a `project` label, the client adds `project=<name>` by rules 2 and 3. An agent's children inherit its labels, so they stay in its project even when they work in another folder, and an agent cannot give them a different one. You can change the label with `fleet label`.

**Known trade-off:** the label is set just *after* the spawn, once the daemon has resolved the folder, so an agent you start is unlabelled for about one round trip (in the GUI, up to a few seconds while it waits for git facts). If it spawns a child in that window, the child does not inherit the project. If setting the label fails, the agent is still placed by its folder ([0140](docs/decisions/0140-projects-workflow.md)).

`fleet ls --project` and `fleet tree --project` apply the rules to each agent. The GUI places whole trees by their **root**.

### In the GUI

- **Picker:** the chip left of the tab strip shows the current view: **All** (every agent) or one project. Click it for a menu of All and the projects, then **New Project…** and **Edit Projects…**. `cmd-alt-p` opens the same list of views as a keyboard picker. The palette has **Switch Project…**, **Switch to Project <name>**, **Switch to All Projects**, **New Project…** and **Edit Projects…**.
- **Tabs:** All and each project have their own tabs and split layouts, saved per target and restored as you left them. A project you have never opened starts with one empty pane. Switching never detaches or kills anything: panes you have opened stay attached while hidden.
- **Filtered:** the sidebar, the graph, the split chooser's agent list and the running/exited counts show the current project. The palette's and `ctrl-tab`'s agents, Search All Agents, spawn approval requests and Clear exited always cover every agent.
- **Badges:** the picker shows what *other* projects hold for you (`rent-web • 1 needs you`, or `3 need you` across several). Its menu shows each project's agents that need you and its ended agents you have not seen there since the app started (`rent-web — 1 needs you · 2 ended`).
- **Notifications** still come from every project. Clicking a notification, an exit toast or an agent in the menu-bar menu, or pressing `cmd-j` (next agent that needs you), switches to that agent's project first; an agent in no project switches to All. In All, nothing switches.
- **Starting agents:** in a project, New agent starts in its default folder (else its first), ahead of Settings › Agents' default folder, and offers the project's folders first; a role's own folder still wins. New terminal keeps the focused agent's folder first, then the project's.
- **Settings › Projects** lists the projects, with **New Project…**, **Edit** and **Delete** (click again to confirm). The form takes a name, comma-separated folders (absolute or `~/…`) and **New agents in**.

With a daemon that has no `projects` module, the picker is hidden.

### Project overseers

A role with `manages = "project"` makes an overseer of one project. For example:

```toml
# ~/.fleet/roles/lead.toml
description       = "Oversees one project's agents"
program           = ["claude"]
instructions_text = "Brief and review the agents of your project. Never merge."
name              = "lead-{n}"
spawnable_by      = ["user"]
manages           = "project"
```

```sh
fleet spawn --role lead --cwd ~/Developer/rent-web      # in the project that holds the folder
fleet spawn --role lead --label project=rent-web        # or name the project yourself
```

- **Reach:** its own descendants, plus every agent whose `project` **label** has exactly the same value as its own. An agent that is in the project only by its folder, with no label, is not reached. It never reaches your root shells, itself, or (outside its own descendants) another overseer: a root agent with `manages = "project"` or `"fleet"`. With no `project` label it reaches only its descendants. The value is its label *now*: relabelling the overseer or a target takes effect at its next request (an attach already open keeps streaming until detached).
- **Who gets it:** only a root agent, one you started. The role must be a user role (`~/.fleet/roles/`) whose `spawnable_by` is not `"any"`.
- **Limits:** as for a fleet overseer, it cannot change labels, approve spawns or answer your questions, its broadcasts stay in its subtree, and its spawns are its descendants (which inherit its project).

**Compared with `manages = "fleet"`:** a fleet overseer reaches every agent on the daemon, whatever its project (except your root shells and itself), and its role must have exactly `spawnable_by = ["user"]`. A project overseer is limited to one label value, so you can run one per project. It is not a sandbox either.

## GUI

`fleetd.app` is a native macOS app (gpui) and a protocol client like `fleet`: it never reads node files, never starts a daemon unless you click for it, and leaves agents running when it quits or crashes. Design: [0028](docs/decisions/0028-gui-client.md).

### Build and install

Requires macOS 13+, Xcode and its Metal toolchain (gpui's shaders are compiled at build time):

```sh
xcodebuild -downloadComponent MetalToolchain   # once
scripts/bundle-macos.sh                        # builds target/release/fleetd.app
open target/release/fleetd.app
```

The bundle holds `fleet-gui`, plus `fleetd` and `fleet` as siblings, so "Start fleetd on this Mac" and "Install agent skill" work without anything on `PATH`. Copy `fleetd.app` to `/Applications` if you like.

The bundle is unsigned. A copy that was downloaded (quarantined) is blocked by Gatekeeper on first open: right-click it and choose Open, or run `xattr -d com.apple.quarantine fleetd.app`. A bundle you built yourself is not quarantined. `scripts/bundle-macos.sh --icon-only` regenerates `assets/logo/fleetd.icns` (macOS 13–15) from `assets/logo/fleetd-icon.svg`; on macOS 26 the icon comes from `assets/logo/fleetd.icon`, compiled with Xcode 26's `actool` while bundling ([ADR 0104](docs/decisions/0104-macos-app-icon.md)).

### Screenshots (for agents)

`scripts/gui-shot.sh` builds the GUI, starts a throwaway fleetd with fixture agents, and saves a PNG of the window, with no Screen Recording prompt, also after a rebuild: the app captures its own window ([ADR 0193](docs/decisions/0193-gui-screenshots-self-capture.md)).

```sh
scripts/gui-shot.sh --theme dark --glass window --open 1,3 --out /tmp/shots/after.png
```

`--theme light|dark|system` and `--glass off|window|chrome` apply to that shot only; `--open` shows agents in panes (fixtures: 1 `lead` with child 2 `helper`, 3 `asker` with a question, 4 `done`); `--setup SCRIPT` replaces the fixtures. Shots go to `--out`, by default `$TMPDIR/fleet-gui-shots/`, never into the repository. `--help` has the rest. Underneath it is `fleet-gui --snapshot <png>`.

### Connecting

On launch the GUI connects to the saved target. If that fails, or nothing is saved and no local daemon answers, a connect sheet offers:
- **Start fleetd on this Mac**: starts a detached local daemon, only when you click.
- **Connect to a remote fleetd**: `user@host`, over `ssh` (your `~/.ssh/config`, keys and agent apply; connections share one ControlMaster). `fleetd` must be installed on the host. ssh runs with `BatchMode=yes` and `ConnectTimeout=10`, so the host must be reachable without a password or host-key prompt (keys or the agent, and a known host). Every reconnect runs `fleetd --stdio` on the host again, which starts the remote daemon if it is not running: a remote daemon you stop comes back within seconds while the GUI is connected to it.
- **Recent targets.**

Not yet verified by hand: connecting to a remote host over ssh, the "Start fleetd on this Mac" flow from a clean state, and the menu-bar item with Dock hiding (Show fleetd, closing the window). They are covered by tests against fakes but are still on the hand-off checklist.

### Layout and keys

- **Sidebar:** one vertical tab per agent (status dot, title, time since start, last line), grouped by project label or working directory. Right-click a tab for Kill or Open in new split. Hovering a tab shows Stop for a running agent, Restart and Remove for an exited or lost one. Label and role chips sit on one line, ending in **+N** when more do not fit; a click on a chip shows the agent like the rest of the row, ⌥-click (or the chip's right-click **Filter by**) filters the sidebar by it, and its right-click **Copy** copies `key=value`. Every icon-only button has a tooltip, with its key binding when it has one.
- **Panes:** rounded cards, up to 4 splits, each with header buttons: Stop (the circled square; Restart and Remove once the agent ended; always on the focused pane, on hover on the others), split right, split down, maximize, close. Close (×) only detaches; only Kill kills. Kill asks first ("Kill agent 7 (claude, ~/fleetd)?"); its "Don't ask again" sets `confirm_kill = false`.

| Key | Action |
|---|---|
| `cmd-d` / `cmd-shift-d` | split right / down |
| `cmd-w` | close the pane (detach) |
| `cmd-shift-w` | kill the focused pane's agent (asks first) |
| `cmd-shift-enter` | maximize or restore the pane |
| `cmd-alt-arrows` | move focus between panes |
| `cmd-1` … `cmd-4` | focus pane 1 to 4 |
| `cmd-n` | new agent |
| `cmd-alt-p` | switch [project](#in-the-gui) |
| `cmd-shift-m` | send text to agents |
| `cmd-shift-c` | Show Changes: the focused agent's diff, in a split beside it |
| `cmd-c` / `cmd-v` | copy / paste |

### Roles in the GUI

[Roles](#roles) replace the old presets. The list is the connected daemon's, so over ssh you see the remote host's roles. With a daemon too old for roles, the GUI falls back to its own `[[gui.presets]]` and the programs on `PATH`. Design: [0135](docs/decisions/0135-m4b-gui-roles.md).

- **New agent** has a button per role. A selected role shows its command, a field for each var (all are needed to spawn), a button for each of its [`models`](docs/decisions/0170-role-models.md) (the first is the default), Prompt, Name, extra Labels, the folder and New worktree. Prompt is a text box: Return adds a line and `cmd-return` spawns. A local folder must exist (`~` works); a remote one cannot start with `~`. **Edit as command** copies the command and labels into a plain spawn, with no role.
- **Split chooser:** keys 4 to 9 are the first six usable roles. A role without vars starts at once; one with vars shows as `Coder…` and opens New agent.
- **Palette:** "New <role>…" for each usable role, and **Save as Role…** for the focused pane's agent.
- **Settings › Roles** lists the roles, read-only, by source, with load errors, and can reveal `~/.fleet/roles` in Finder (local daemon only).
- **Save as role…** (the sidebar and pane menus, the palette and New agent) writes a user role. Replacing a role file loses its comments. A copy of a role with `models` has a Models field; clear it for a program that takes no model.
- An agent's role shows as a chip on its sidebar row, pane header and graph card. The sidebar filter takes `role:<name>`. **Duplicate** reopens New agent with the same role, model, vars and prompt ([0177](docs/decisions/0177-gui-model-picker.md)).

### Changes and worktrees

For agents in a git checkout (and a daemon with the `git-worktree` module):

- **Show Changes** (⇧⌘C; the sidebar, graph and pane menus; the palette's "Show Changes: <agent>"; an ended agent's summary) opens a read-only **diff pane** in a split beside the agent's terminal, or focuses the one it already has. The header shows the worktree and branch, what it is against, files changed and `+/−`, a refresh button and the base / uncommitted / committed choice; a file list on the left (↑/↓ or click to jump, space to collapse) and the unified diff on the right with line numbers. It refreshes on open, with ⌘R or the button, and when the agent turns waiting, done or ended; never on a timer. Huge diffs stay cheap: only the rows on screen are drawn, and files past the caps start collapsed and load on expand. Diff panes are not saved across a relaunch.
- **New agent** with a folder in a git checkout has a **New worktree** checkbox (remembered per target) with Slug, Branch (placeholder `fleet/<slug>`) and Base (placeholder: the default branch). Spawn then runs `git-worktree.new-agent` instead of a plain spawn.
- **Archive Worktree…** (the sidebar, graph and pane menus, for an ended agent in a worktree, and the palette) asks first. A refusal shows its reason with **Archive Anyway**, except when an agent is still running there.
- **Run Action…** (palette) lists every action the daemon offers and renders a form from each one's parameters (a destructive one asks first; **Back** or Escape returns to the form); results show as a toast, a new agent, or a pane (diff, table or text); a refusal offers "Run Anyway" where a retry makes sense.

### Agent tree and graph

Agents that spawn agents (see [Agents that spawn agents](#agents-that-spawn-agents)) show up as a tree in the GUI. Design: [0073](docs/decisions/0073-graph-view.md), [0074](docs/decisions/0074-sidebar-tree-and-fleet-tree.md), [0089](docs/decisions/0089-graph-message-lines.md).

**Sidebar tree.**
- Children are indented under their parent, within a sidebar group (a child whose parent is in another group starts a tree of its own there).
- A parent with more than 3 children starts collapsed and shows `▸ N`. Your open/closed choice is kept for the session only.
- An ended parent stays, greyed, while it has children.
- A filter keeps the ancestors of a match (dimmed if they do not match themselves) and opens every branch.
- **Remove Exited Agents** removes ended branches: every ended agent with no running agent below it.
- A new child (an agent with a parent that appears after you connected) has its row tinted for about 2.5 s, as a notice that an agent spawned an agent.

**Graph view.** ⌘⇧G, the titlebar's graph button or *Show or Hide the Agent Graph* in the palette replaces the sidebar and panes with a full-window graph; the same key goes back. (In a terminal, ⌘⇧G is Find Previous while its find bar is open.)
- **Cards:** one per agent, with a status dot, name, run time, `program · project`, the last output line ("Waiting: <note>" for a calm wait) and, when collapsed, `N children`. Edges run from parent to child. Cards sit in a box for the machine and one for each project (the `project` label, else the git root of the working directory, else the directory). Ended cards are dimmed. A card that needs you has the warning colour; the accent marks the selected card.
- **Status dots:** solid when the agent reported its status or has ended, hollow for a running agent whose status is a guess.
- **Navigation:** pan by dragging the background or scrolling; zoom 25–200 % with ⌘+, ⌘−, ⌘0, ⌘-scroll or a pinch (below 60 % a card shows only its dot, name and run time). `/` filters by name, program, folder, label, status or id (⏎ returns to the graph, Esc clears, a second Esc gives the keys back).

| Key | Action |
|---|---|
| ← / → | parent / first child |
| ↑ / ↓ | the card above / below in the same column |
| click | select the card (an open terminal panel follows) |
| Space or ⏎ | open the **terminal panel** for the selected card, or give it the keys |
| ⌘⏎ or double-click | open the agent (closes the graph and focuses its pane) |
| C | collapse or expand the subtree |
| Esc | close the terminal panel; with no panel, back to the panes without opening |
| ⌫ | **Stop subtree**: asks first (always), then kills each running agent, deepest first |
| ⇧⌫ | **Remove subtree**: only when everything in it has ended; asks first when it is more than one agent |

- **Terminal panel:** the selected agent's live terminal, docked to the right of the graph (over it in a narrow window). Type into it, scroll, find (⌘F) and copy as in a pane; it never resizes the agent or changes your panes. Esc in it gives the keys back to the graph, Esc again closes it. Drag its left edge to resize it (kept for the session; double-click resets). Its title shows the agent's state and has *Open in Pane*, *Actions…* (the row menu) and a close button. An agent that exits keeps its last screen, marked *Exited*.
- **Message lines:** while the graph is shown, a line with an arrowhead joins two agents when one messaged the other (`message`, `question` or `answer`; not status or exit reports, and not messages to or from you). Lines are accent-coloured, fade over 5 minutes, and show the newest 24 pairs. They appear within about 2 s. No message text is shown.
- **Spawn refused:** a spawn over a quota shows on the parent's card for a few seconds.

### Questions and spawn requests

- **Questions.** An agent that asked with `fleet report waiting --question …` is "needs you". Its sidebar row and the strip under its pane header show the question with one button per choice (a click answers at once) and **Reply…**, which opens an Answer sheet with the question, the choices and a text box (Return adds a line, `cmd-return` sends). A graph card shows the question in place of the last output line, with **Reply…**. The same answer is `fleet answer`. If the agent replaced the question meanwhile, your answer to the old one is refused.
- **Spawn requests.** With `[node] spawn_approval = true`, each waiting spawn is a card at the top of the sidebar (at the top right in the graph): "*name* (*id*) wants to start an agent", its command, folder and labels, and **Deny** / **Approve**. The same as `fleet pending`, `fleet approve` and `fleet deny`. There is no notification or countdown; `fleet pending` shows the time left. A daemon from before approval shows nothing here.

### Menu bar

A status item is always present: Show fleetd, the running agents, New agent…, Switch fleetd…, Restart fleetd, Install agent skill and Quit. The app menu has Switch fleetd…, Install agent skill and Quit too. File, Edit, Agent, View and Window hold every app shortcut (new agent, terminal and tab, splits, close and reopen; restart, kill, rename, peek, Show Changes; the graph, Switch Project…, the sidebar's filter, status filters, grouping and Collapse/Expand All Groups; next and previous agent and the focus moves); the palette has all of these too. Closing the window keeps the app resident (the Dock icon hides); Show fleetd brings it back (not yet verified by hand, see above). **Quit only quits the GUI; agents keep running.**

### Configuration

`~/.fleet/config.toml`, table `[gui]` (all optional):

| Key | Default | |
|---|---|---|
| `connection` | absent | `"local"` or `"ssh://[user@]host"`; the GUI writes this one |
| `default_command` | `["claude"]` | what New agent runs |
| `font_family` | `"SF Mono"` | terminal font; SF Mono is loaded from Terminal.app, any other family must be installed; Menlo when it is not |
| `font_size` | `13` | |
| `option_as_meta` | `"both"` | which Option sends Esc-prefixed keys: `left`, `right`, `both` or `none` (a bool still reads: `true` is `both`); the other Option types `#` `@` `€` on non-US layouts |
| `agent_emoji` | `false` | each agent's emoji in place of its colour swatch (row) and terminal icon (pane header) |
| `confirm_kill` | `true` | ask before killing an agent; the question's "Don't ask again" writes `false` |
| `presets` | absent | **deprecated:** the daemon reads these as [roles](#roles) (`[[gui.presets]]` tables with `name`, `command` (an array) and optional `labels`); setting the key, even to `[]`, turns the built-in roles off |

For example:

```toml
[[gui.presets]]
name = "Claude (continue)"
command = ["claude", "--continue"]
labels = { role = "dev" }
```

The GUI keeps its own state (recent targets, directories and commands, layouts) in `~/.fleet/gui-state.toml`. `--state-dir` and `--target` override both for one launch.

### Performance

Advisory figures from one local wall run on a dev Mac (local wall numbers are advisory; CI is authoritative and records the baselines): cold start (`gui_cold_start_ns`) about 152 ms against a 200 ms budget, input to render (`input_to_render_ns`) about 12.9 ms and under a 50-agent flood (`input_to_render_flood50_ns`) about 11.8 ms, against 16 ms. These metrics need an unlocked, awake GUI session on the perf-wall runner; see [`bench/README.md`](bench/README.md).

## Remote agents

**TBD** (M6). Today you can already reach a daemon on another host with `ssh host fleetd --stdio`. Planned: `fleet node add user@host` installs `fleetd` on a Linux or macOS host over SSH and runs it as a user service. Agents run there and you attach from your machine. See [0011](docs/decisions/0011-remote-nodes.md).

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

Performance budgets are enforced in CI, and regressions need explicit approval. Read [`bench/README.md`](bench/README.md) and [`CLAUDE.md`](CLAUDE.md) before changing anything on a hot path.
