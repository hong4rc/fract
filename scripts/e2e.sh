#!/bin/bash
# The checks are jq programs in single quotes: $v is jq's, not the shell's.
# shellcheck disable=SC2016
# Automated end-to-end test on the real Mac, about two minutes, no person
# needed:
#   bash scripts/e2e.sh
#   FRACT_APP=dist/Fract.app bash scripts/e2e.sh    (that bundle, not a new build)
# It opens three throwaway test windows and runs Fract in test mode, which
# manages only those windows: none of yours move. It does need AeroSpace to be
# quit while it runs (two window managers would fight over the test windows),
# and the screen unlocked (macOS hides every window while locked). AeroSpace is
# started again at the end if it was running.
# Each check prints PASS or FAIL; results go to ~/Library/Logs/Fract/e2e.txt.
# Exit status: 0 all passed, 1 a check failed, 3 the Mac is not ready.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
if [[ -n ${FRACT_APP:-} ]]; then
  FRACT_APP=$(cd "$FRACT_APP" && pwd)
  export FRACT_APP
fi
F="${FRACT_APP:-$ROOT/dist/Fract.app}/Contents/MacOS/fract"
TESTWIN="$ROOT/spikes/phase0/target/release/testwin"
LOG="$HOME/Library/Logs/Fract/fract.log"
OUT="$HOME/Library/Logs/Fract/e2e.txt"
CFG="$HOME/Library/Application Support/Fract/e2e-config.toml"
STATE="$HOME/Library/Application Support/Fract/state.json"
HINTS="$HOME/Library/Application Support/Fract/hints.json"

locked() {
  python3 - <<'EOF'
import ctypes, ctypes.util, sys
cg = ctypes.cdll.LoadLibrary(ctypes.util.find_library("CoreGraphics"))
cf = ctypes.cdll.LoadLibrary(ctypes.util.find_library("CoreFoundation"))
cg.CGSessionCopyCurrentDictionary.restype = ctypes.c_void_p
cf.CFCopyDescription.restype = ctypes.c_void_p
cf.CFCopyDescription.argtypes = [ctypes.c_void_p]
cf.CFStringGetCString.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_long, ctypes.c_uint32]
buf = ctypes.create_string_buffer(8192)
cf.CFStringGetCString(cf.CFCopyDescription(cg.CGSessionCopyCurrentDictionary()), buf, 8192, 0x08000100)
sys.exit(0 if b"CGSSessionScreenIsLocked = 1" in buf.value else 1)
EOF
}

if locked; then
  echo "The screen is locked: macOS shows Fract no windows and the keychain cannot sign. Unlock first." >&2
  exit 3
fi

# Keep the display awake (no idle lock) for as long as this script runs.
caffeinate -d -i -u -w $$ &

mkdir -p "$(dirname "$OUT")" "$(dirname "$CFG")"
: >"$OUT"
note() { echo "$*" | tee -a "$OUT"; }
note "e2e run, $(date '+%Y-%m-%d %H:%M')"

PASS=0
FAIL=0
TPID=""
PIPE=$(mktemp -u -t fract-testwin)
AEROSPACE_WAS_RUNNING=""
SERVICE="gui/$(id -u)/dev.fract.Fract"
SERVICE_PLIST="$HOME/Library/LaunchAgents/dev.fract.Fract.plist"
SERVICE_WAS_LOADED=""

# Your everyday daemon stops for the run and starts again at the end. The
# launchd service is unloaded: it would ignore the test daemon's options and
# manage every window.
unload_service() {
  if launchctl print "$SERVICE" >/dev/null 2>&1; then
    SERVICE_WAS_LOADED=1
    launchctl bootout "$SERVICE"
  else
    bash "$ROOT/scripts/run-daemon.sh" --stop >/dev/null
  fi
  for _ in $(seq 50); do pgrep -f "Fract.app/Contents/MacOS/fract daemon" >/dev/null || break; sleep 0.1; done
  # The layout your daemon just saved: the test daemon would overwrite it.
  if [[ -f $HINTS ]]; then cp -p "$HINTS" "$HINTS.e2e"; fi
}
reload_service() {
  bash "$ROOT/scripts/run-daemon.sh" --stop >/dev/null 2>&1 || true
  if [[ -f $HINTS.e2e ]]; then mv -f "$HINTS.e2e" "$HINTS"; fi
  [[ -n $SERVICE_WAS_LOADED ]] || return 1
  launchctl bootstrap "gui/$(id -u)" "$SERVICE_PLIST"
}

# --- helpers -----------------------------------------------------------------
# The test windows as JSON (pid filter), and the main monitor's usable area.
wins() { "$F" list-windows --json | jq --argjson pid "$TPID" '[.[] | select(.pid == $pid and .class != "ignore")] | sort_by(.frame.x, .frame.y)'; }
visible() { "$F" list-monitors --json | jq '[.[] | select(.main)][0].visible'; }
# jq definitions every check can use: near(a; b), on_screen(frame).
JQ_DEFS='def near(a; b): ((a - b) | fabs) <= 4;
def on_screen(f): (f.x + f.width / 2) as $x | (f.y + f.height / 2) as $y
  | $x >= $v.x and $x < $v.x + $v.width and $y >= $v.y and $y < $v.y + $v.height;'
# Waits up to 4 seconds for a jq condition on the test windows to hold.
holds() {
  local expr=$1
  for _ in $(seq 40); do
    if wins | jq -e --argjson v "$(visible)" "$JQ_DEFS $expr" >/dev/null 2>&1; then return 0; fi
    sleep 0.1
  done
  return 1
}
check() { # name jq-condition
  if holds "$2"; then
    note "PASS $1"
    PASS=$((PASS + 1))
  else
    note "FAIL $1"
    wins | jq -c '[.[] | {id, focused, workspace, frame}]' >>"$OUT" 2>/dev/null || true
    FAIL=$((FAIL + 1))
  fi
}
run() { "$F" "$@" >>"$OUT" 2>&1 || note "  (fract $* answered with an error)"; }
id_at() { wins | jq -r ".[$1].id"; } # by position, left to right
focused_id() { wins | jq -r '[.[] | select(.focused)][0].id // empty'; }
daemon_pid() { pgrep -f "Fract.app/Contents/MacOS/fract daemon" | head -1; }
start_daemon() { bash "$ROOT/scripts/run-daemon.sh" -- --timing --only-pid "$TPID" --config "$CFG" >/dev/null; }
enable() { for _ in $(seq 30); do "$F" enable on >/dev/null 2>&1 && return 0; sleep 0.2; done; "$F" enable on; }

cleanup() {
  "$F" enable off >/dev/null 2>&1 || true
  [[ -n $TPID ]] && kill "$TPID" 2>/dev/null || true
  rm -f "$PIPE"
  # Back to the everyday daemon: through the service when it was loaded,
  # otherwise watching only, all windows.
  reload_service || bash "$ROOT/scripts/run-daemon.sh" >/dev/null 2>&1 || true
  rm -f "$CFG"
  if [[ -n $AEROSPACE_WAS_RUNNING ]]; then pgrep -xq AeroSpace || open -g -a AeroSpace; fi
}
trap cleanup EXIT

# --- setup -------------------------------------------------------------------
echo "Building Fract and the test windows..."
(cd "$ROOT/spikes/phase0" && cargo build --release --quiet --bin testwin)
printf 'config-version = 1\nmenu-bar = true\n' >"$CFG"
if pgrep -xq AeroSpace; then
  AEROSPACE_WAS_RUNNING=1
  osascript -e 'quit app "AeroSpace"' >/dev/null 2>&1 || true
  for _ in $(seq 50); do pgrep -xq AeroSpace || break; sleep 0.1; done
  pgrep -xq AeroSpace && { note "AeroSpace did not quit"; exit 3; }
fi
unload_service
mkfifo "$PIPE"
"$TESTWIN" 3 <"$PIPE" >/dev/null &
TPID=$!
exec 3>"$PIPE" # a line sent here takes test window 1 in or out of fullscreen
sleep 1.5
START=$(wc -l <"$LOG")
start_daemon
enable
note "test windows: process $TPID; area $(visible | jq -c .)"

# --- checks ------------------------------------------------------------------
check "three windows tile side by side in equal thirds" \
  'length == 3 and all(.[]; near(.frame.y; $v.y) and near(.frame.height; $v.height) and near(.frame.width; $v.width / 3))'

L=$(id_at 0)
M=$(id_at 1)
run focus left; run focus left
check "focus left reaches the leftmost window" "[.[] | select(.focused)][0].id == $L"
run focus right
check "focus right moves one window right" "[.[] | select(.focused)][0].id == $M"

run move right
check "move right swaps the focused window with its neighbour" ".[2].id == $M"
run move left

run resize smart +100
check "resize grows the focused window by 100 points" "([.[] | select(.id == $M)][0].frame.width) | near(.; \$v.width / 3 + 100)"
run balance-sizes
check "balance-sizes gives equal thirds again" 'all(.[]; near(.frame.width; $v.width / 3))'

run layout v_tiles
check "layout v_tiles stacks the windows" 'all(.[]; near(.frame.x; $v.x) and near(.frame.width; $v.width) and near(.frame.height; $v.height / 3))'
run layout h_tiles
check "layout h_tiles puts them side by side again" 'all(.[]; near(.frame.width; $v.width / 3))'

run layout accordion
check "layout accordion overlaps the windows" 'all(.[]; .frame.width > $v.width * 0.9)'
run layout tiles

W=$(focused_id)
run move-node-to-workspace 2
check "move-node-to-workspace parks the window off screen" "([.[] | select(.id == $W)][0].frame) as \$f | (on_screen(\$f) | not)"
check "the other two share the screen" "[.[] | select(.id != $W)] | all(.[]; near(.frame.width; \$v.width / 2))"
run workspace 2
check "workspace 2 shows the window full size and parks the others" \
  "([.[] | select(.id == $W)][0].frame | near(.width; \$v.width)) and ([.[] | select(.id != $W)] | all(.[]; on_screen(.frame) | not))"
run workspace-back-and-forth
check "workspace-back-and-forth returns" "[.[] | select(.id != $W)] | all(.[]; on_screen(.frame))"

run layout floating
F_ID=$(focused_id)
# Workspace 1 holds two windows now (one went to workspace 2): the one left in
# the tiles fills the screen, and the floating one keeps its half.
check "layout floating takes the window out of the tiles" \
  "([.[] | select(.id != $F_ID) | select(on_screen(.frame))] | length == 1 and all(.[]; near(.frame.width; \$v.width))) and ([.[] | select(.id == $F_ID)][0].frame | near(.width; \$v.width / 2))"
run layout tiling

# macOS fullscreen and back: macOS lists no window while it changes Space, and
# each window must still be on its own workspace afterwards. Named by macOS's
# window number: Fract's own id can change on the way in. Left within 5
# seconds, before the safety rescan: only then did windows get lost. The wait
# at the end is longer than the settle time and that rescan.
HOMES='([.[] | {n: ."native-id", workspace}] | sort_by(.n))'
BEFORE=$(wins | jq -c "$HOMES")
FS=$(wins | jq '[.[] | select(.focused)][0]."native-id"')
fs_id() { wins | jq -r ".[] | select(.\"native-id\" == $FS) | .id"; }
run macos-native-fullscreen on --window-id "$(fs_id)"
check "a window goes into macOS fullscreen" "any(.[]; .\"native-id\" == $FS and .fullscreen)"
sleep 1
run macos-native-fullscreen off --window-id "$(fs_id)"
sleep 9
check "after fullscreen every window is on its own workspace" "$HOMES == $BEFORE"

restart() {
  run quit
  for _ in $(seq 50); do [[ -z $(daemon_pid) ]] && break; sleep 0.1; done
  start_daemon
  enable
}
restart
sleep 3
check "a quit and a start put every window back on its workspace" "$HOMES == $BEFORE"

# A start behind a fullscreen window finds none of the others, as one while
# the screen is locked does. It must wait, or it takes them for new windows.
echo >&3
check "test window 1 goes into fullscreen by itself" 'any(.[]; .fullscreen)'
sleep 2
restart
sleep 3
WAITS=$("$F" ping | jq '.enabled == false')
check "a start behind a fullscreen window waits" "$WAITS"
echo >&3
sleep 10
check "a start behind a fullscreen window puts every window back" "$HOMES == $BEFORE"

# Crash safety: kill -9 while a window is parked; the restart brings it back.
C=$(focused_id)
run move-node-to-workspace 9
check "the window for the crash test is parked" "([.[] | select(.id == $C)][0].frame) as \$f | (on_screen(\$f) | not)"
sleep 0.5
note "state file before the kill: $([[ -f $STATE ]] && echo present || echo missing)"
kill -9 "$(daemon_pid)"
sleep 1
start_daemon
sleep 3
check "after kill -9 and a restart, every test window is back on screen" 'length == 3 and all(.[]; on_screen(.frame))'
note "state file after the restart: $([[ -f $STATE ]] && echo still-present || echo removed)"

enable
run close --window-id "$(id_at 0)"
check "close --window-id closes that window" 'length == 2'
"$F" enable off >>"$OUT" 2>&1 || true
check "enable off leaves every window on screen" 'all(.[]; on_screen(.frame))'

# --- timing ------------------------------------------------------------------
note "--- timing ---"
tail -n +"$((START + 1))" "$LOG" | awk '
  /timing: / && / took / { split($0, a, " took "); split(a[2], b, " "); f += b[1]; n++; if (b[1] > fm) fm = b[1] }
  /frames written in / { split($0, a, "written in "); split(a[2], b, " "); w += b[1]; m++; if (b[1] > wm) wm = b[1] }
  END {
    if (n) printf "commands: %d, Fract time average %.3f ms, max %.3f ms\n", n, f / n, fm
    if (m) printf "frame writes: %d batches, average %.2f ms, max %.2f ms\n", m, w / m, wm
  }' | tee -a "$OUT"
DP=$(daemon_pid)
note "daemon: $(ps -o rss= -p "$DP" | awk '{printf "%.1f MB resident", $1 / 1024}'), $(footprint "$DP" 2>/dev/null | awk -F'Footprint: ' '/Footprint/ { split($2, a, " [(]"); print a[1]; exit }') footprint"

note "--- $PASS passed, $FAIL failed ---"
((FAIL == 0))
