#!/bin/sh
# Screenshots a freshly built fleet-gui, unattended (ADR 0193):
#   scripts/gui-shot.sh [--theme light|dark|system] [--glass off|window|chrome]
#                       [--out PNG] [--open IDS] [--setup SCRIPT] [--settle-ms MS]
#                       [--state-dir DIR] [--no-build]
#
# Builds fleet-gui, fleetd and fleet (debug), starts a throwaway fleetd in a
# temporary state directory, spawns fixture agents, runs
# `fleet-gui --snapshot` against it and prints the PNG's path and size. The
# app captures its own window: no Screen Recording permission, no prompt,
# however often it is rebuilt.
#
#   --out PNG          where the PNG goes (default:
#                      $TMPDIR/fleet-gui-shots/gui-<theme>-<glass>-<time>.png,
#                      outside the repo; keep screenshots out of the repo)
#   --theme, --glass   for this shot only (default: system, off)
#   --open IDS         agents shown in panes: the first in the focused pane,
#                      the rest in splits (comma-separated ids; the default
#                      fixtures are 1 lead, 2 helper, 3 asker, 4 done)
#   --setup SCRIPT     run SCRIPT (sh) instead of the default fixtures; it gets
#                      $FLEET (the fleet CLI for the throwaway daemon, e.g.
#                      `$FLEET spawn --name x -- sh -c '...'`) and $FLEET_BIN
#                      (the fleet binary, for commands agents run themselves)
#   --settle-ms MS     how long the window draws before the shot (default 1500)
#   --state-dir DIR    use the fleetd already running there (no fixtures,
#                      nothing started or stopped) instead
#   --no-build         use the binaries already built
#
# Exit codes: 0 shot written; 3 fleet-gui could not connect; 4 no frame
# within 30 s (locked screen, sleeping display); 5 capture failed; 64 usage;
# otherwise the failing step's code. Paths must not contain spaces.
set -eu
cd "$(dirname "$0")/.."

theme=system
glass=off
out=
open=
setup=
settle=
state_dir=
build=1
while [ $# -gt 0 ]; do
  case "$1" in
    --theme | --glass | --out | --open | --setup | --settle-ms | --state-dir)
      [ $# -ge 2 ] || { echo "gui-shot: $1 needs a value" >&2; exit 64; }
      case "$1" in
        --theme) theme=$2 ;;
        --glass) glass=$2 ;;
        --out) out=$2 ;;
        --open) open=$2 ;;
        --setup) setup=$2 ;;
        --settle-ms) settle=$2 ;;
        --state-dir) state_dir=$2 ;;
      esac
      shift 2
      ;;
    --no-build) build=0; shift ;;
    -h | --help) sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "gui-shot: unknown option $1 (see --help)" >&2; exit 64 ;;
  esac
done

target_dir=${CARGO_TARGET_DIR:-target}
case "$target_dir" in
  /*) ;;
  *) target_dir="$(pwd)/$target_dir" ;;
esac
bin="$target_dir/debug"
if [ "$build" = 1 ]; then
  cargo build --quiet -p fleet-gui -p fleetd -p fleet-cli
fi

if [ -z "$out" ]; then
  dir="${TMPDIR:-/tmp}"
  dir="${dir%/}/fleet-gui-shots"
  out="$dir/gui-$theme-$glass-$(date +%Y%m%d-%H%M%S)-$$.png"
fi
mkdir -p "$(dirname "$out")"
case "$out" in
  /*) ;;
  *) out="$(cd "$(dirname "$out")" && pwd)/$(basename "$out")" ;;
esac

daemon=
cleanup() {
  if [ -n "$daemon" ]; then
    kill "$daemon" 2>/dev/null || true
    wait "$daemon" 2>/dev/null || true
  fi
  if [ -n "${scratch:-}" ]; then
    rm -rf "$scratch"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -z "$state_dir" ]; then
  # Short: the socket path must fit in sun_path (104 bytes).
  scratch=$(mktemp -d /tmp/fleet-shot.XXXXXX)
  state_dir=$scratch
  "$bin/fleetd" --state-dir "$state_dir" >"$scratch/fleetd.out" 2>&1 &
  daemon=$!
  i=0
  until [ -S "$state_dir/fleetd.sock" ]; do
    i=$((i + 1))
    if [ $i -gt 100 ] || ! kill -0 "$daemon" 2>/dev/null; then
      echo "gui-shot: fleetd did not start:" >&2
      cat "$scratch/fleetd.out" >&2
      exit 1
    fi
    sleep 0.1
  done
  FLEET="$bin/fleet --state-dir $state_dir"
  FLEET_BIN="$bin/fleet"
  export FLEET FLEET_BIN
  if [ -n "$setup" ]; then
    sh "$setup"
  else
    # 1 lead (spawns 2 helper), 3 asker (an open question), 4 done (exited).
    $FLEET spawn --name lead -- sh -c "
      printf '\033[1mlead\033[0m: planning the change\n'
      printf '  \033[32m✓\033[0m read the issue\n  \033[33m…\033[0m spawning a helper\n'
      '$FLEET_BIN' --state-dir '$state_dir' spawn --name helper -- sh -c 'echo helper: reviewing; sleep 600' >/dev/null
      sleep 600" >/dev/null
    # Wait for helper, so the ids stay 1-4 in this order.
    i=0
    until $FLEET ls 2>/dev/null | grep -q helper; do
      i=$((i + 1))
      [ $i -le 100 ] || { echo "gui-shot: fixture helper did not start" >&2; exit 1; }
      sleep 0.1
    done
    $FLEET spawn --name asker -- sh -c "
      echo 'asker: needs a decision'
      '$FLEET_BIN' --state-dir '$state_dir' report waiting \
        --question 'Which layout should the sidebar use for sub-agents?' \
        --choice 'Tree guides' --choice 'Indent only'
      sleep 600" >/dev/null
    $FLEET spawn --name done -- sh -c "echo 'done: all green'; exit 0" >/dev/null
  fi
  sleep 0.5
fi

set -- --state-dir "$state_dir" --snapshot "$out" --theme "$theme" --glass "$glass"
[ -n "$open" ] && set -- "$@" --open "$open"
[ -n "$settle" ] && set -- "$@" --settle-ms "$settle"
"$bin/fleet-gui" "$@"
