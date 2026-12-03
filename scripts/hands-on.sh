#!/bin/bash
# Everything in phases 2 to 5 that needs a person at the keyboard, about
# 20 minutes:
#   bash scripts/hands-on.sh
# It quits AeroSpace, lets Fract manage your windows while you try each
# feature, runs a crash test and a benchmark against AeroSpace, then brings
# every window back and starts AeroSpace again, even if something fails.
# Results are kept in ~/Library/Logs/Fract/hands-on.txt.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
F="$ROOT/dist/Fract.app/Contents/MacOS/fract"
LOG="$HOME/Library/Logs/Fract/fract.log"
OUT="$HOME/Library/Logs/Fract/hands-on.txt"
SUPPORT="$HOME/Library/Application Support/Fract"
CONFIG="$HOME/.config/fract/fract.toml"

SERVICE="gui/$(id -u)/dev.fract.Fract"
SERVICE_PLIST="$HOME/Library/LaunchAgents/dev.fract.Fract.plist"
SERVICE_WAS_LOADED=""

# The launchd service would ignore the test daemon's options and manage every
# window, so it is unloaded for the run and loaded again at the end.
unload_service() {
  launchctl print "$SERVICE" >/dev/null 2>&1 || return 0
  SERVICE_WAS_LOADED=1
  launchctl bootout "$SERVICE"
  for _ in $(seq 50); do pgrep -f "Fract.app/Contents/MacOS/fract daemon" >/dev/null || return 0; sleep 0.1; done
}
reload_service() {
  [[ -n $SERVICE_WAS_LOADED ]] || return 1
  bash "$ROOT/scripts/run-daemon.sh" --stop >/dev/null 2>&1 || true
  launchctl bootstrap "gui/$(id -u)" "$SERVICE_PLIST"
}

note() { echo "$*" | tee -a "$OUT"; }
pause() { read -r -p "$1 Then press Enter here. " _; }
ask() { local a; read -r -p "$1 (y/n): " a; [[ $a == y* ]]; }
now() { perl -MTime::HiRes=time -e 'printf "%.6f", time'; }
cpu() { ps -o time= -p "$1" | awk -F: '{ print $1 * 60 + $2 }'; }
memory() { footprint "$1" 2>/dev/null | awk -F'Footprint: ' '/Footprint/ { split($2, a, " [(]"); print a[1]; exit }'; }
daemon_pid() { pgrep -f "Fract.app/Contents/MacOS/fract daemon" | head -1; }
# Windows whose middle is on no monitor (parked or lost).
off_screen() {
  "$F" list-windows --json | jq --argjson mons "$("$F" list-monitors --json)" '
    [ .[] | select(.class != "ignore" and .minimized == false and .frame != null)
      | (.frame.x + .frame.width / 2) as $x | (.frame.y + .frame.height / 2) as $y
      | select([ $mons[] | .frame | select($x >= .x and $x < .x + .width and $y >= .y and $y < .y + .height) ] | length == 0)
    ] | length'
}

quit_aerospace() {
  pgrep -xq AeroSpace || return 0
  osascript -e 'quit app "AeroSpace"' >/dev/null 2>&1 || true
  for _ in $(seq 50); do pgrep -xq AeroSpace || return 0; sleep 0.1; done
  echo "AeroSpace did not quit; quit it from its menu bar icon, then run this again." >&2
  exit 1
}

finish() {
  "$F" enable off >/dev/null 2>&1 || true
  reload_service || true
  pgrep -xq AeroSpace || open -g -a AeroSpace
}

mkdir -p "$(dirname "$OUT")" "$SUPPORT"
: >"$OUT"
note "hands-on run, $(date '+%Y-%m-%d %H:%M')"

# --- config -----------------------------------------------------------------
if [[ ! -f $CONFIG ]]; then
  TEST_CONFIG="$SUPPORT/hands-on-config.toml"
  echo "You have no Fract config yet. Converting your AeroSpace config..."
  "$F" import-aerospace >"$TEST_CONFIG" 2>"$SUPPORT/import-notes.txt" || {
    echo "import failed:"
    cat "$SUPPORT/import-notes.txt"
    exit 1
  }
  # The replacements for the browser, Thunderbird and Zoom script rules
  # (the backticks are literal markdown fences, not shell).
  # shellcheck disable=SC2016
  sed -n '/^```toml/,/^```/p' "$ROOT/docs/aerospace-migration.md" | sed '1d;$d' >>"$TEST_CONFIG"
  note "config: converted from AeroSpace ($TEST_CONFIG); left out:"
  tee -a "$OUT" <"$SUPPORT/import-notes.txt"
  if ask "Save it as your Fract config ($CONFIG)?"; then
    mkdir -p "$(dirname "$CONFIG")"
    cp "$TEST_CONFIG" "$CONFIG"
  else
    CONFIG="$TEST_CONFIG"
  fi
fi
note "config in use: $CONFIG"

echo "Building Fract and restarting it with timing on..."
echo "(macOS may ask for your login keychain password to sign Fract; allow it.)"
unload_service
trap finish EXIT
bash "$ROOT/scripts/run-daemon.sh" -- --timing --config "$CONFIG" >/dev/null

# --- part 0: the automated test ----------------------------------------------
echo
echo "Part 0: the automated test (about two minutes, throwaway test windows only)."
if bash "$ROOT/scripts/e2e.sh"; then
  note "automated test: all checks passed (details in ~/Library/Logs/Fract/e2e.txt)"
else
  note "automated test: some checks FAILED (details in ~/Library/Logs/Fract/e2e.txt)"
fi
# e2e.sh restarts AeroSpace; part 1 quits it again.
bash "$ROOT/scripts/run-daemon.sh" -- --timing --config "$CONFIG" >/dev/null

# --- part 1: tiling and layouts ----------------------------------------------
echo
echo "Part 1 of 5: tiling. AeroSpace quits now and starts again at the end."
pause "Ready?"
quit_aerospace
START=$(wc -l <"$LOG")
# Fract notices AeroSpace is gone within a moment.
for _ in $(seq 30); do "$F" enable on 2>/dev/null && break; sleep 0.2; done
"$F" ping --json | grep -q '"enabled": true' || { "$F" enable on; exit 1; }
cat <<'EOF'

Try, with your usual AeroSpace keys:
  focus and move in all four directions; resize bigger and smaller;
  layout tiles/accordion and horizontal/vertical (alt-slash, alt-comma);
  float and unfloat a window (alt-shift-space);
  the service mode (alt-shift-semicolon): r flattens, f floats, esc goes back,
    alt-shift + direction joins two windows;
  open a new window, close one, minimize one and bring it back,
    Command-H an app and bring it back;
  open a browser sign-in popup (it should float; a normal new tab window tiles);
  drag a tiled window's edge (the neighbours follow); drag a tiled window onto
    another one and let go (they swap); drag it onto empty space (it snaps back);
  look at the menu bar: it shows the workspace name (and the mode in service mode);
  lock the screen and unlock it (the layout should stay as it was).
EOF
pause "When you are done,"
read -r -p "Anything that felt wrong in part 1? (one line, or Enter): " r1
note "[owner] part 1: ${r1:-fine}"

# --- part 2: workspaces ------------------------------------------------------
echo
echo "Part 2 of 5: workspaces."
cat <<'EOF'
Try:
  alt-1 ... alt-9 and alt-letters to switch; alt-shift-<n> to send a window away;
  alt-tab to go back and forth;
  Command-Tab to an app whose window is on another workspace (Fract should
    switch to that workspace), then quit that app with Command-Q (Fract should
    go back to the workspace you came from if that one is now empty, or stay
    and focus the next window there);
  fract focus-back-and-forth (or bind it) to jump to the window before;
  pick a workspace from the menu bar menu;
  look at the bottom-right corner: a hidden window may leave a thin sliver.
EOF
pause "When you are done,"
"$F" list-workspaces | tee -a "$OUT"
read -r -p "Was a sliver of hidden windows visible in the corner? (y/n): " sliver
read -r -p "Anything that felt wrong in part 2? (one line, or Enter): " r2
note "[owner] sliver: $sliver; part 2: ${r2:-fine}"

# --- part 3: crash safety ----------------------------------------------------
echo
echo "Part 3 of 5: crash safety. The focused window goes to workspace 9, then"
echo "Fract is killed with kill -9 while that window is hidden, then restarted."
if ask "Run it?"; then
  "$F" move-node-to-workspace 9
  sleep 1
  before=$(off_screen)
  note "crash test: $before windows off screen before the kill"
  kill -9 "$(daemon_pid)"
  sleep 1
  bash "$ROOT/scripts/run-daemon.sh" -- --timing --config "$CONFIG" >/dev/null
  sleep 4
  after=$(off_screen)
  note "crash test: $after windows off screen after the restart (want 0)"
  grep -E "state file|brought back" "$LOG" | tail -3 | tee -a "$OUT"
  for _ in $(seq 30); do "$F" enable on 2>/dev/null && break; sleep 0.2; done
fi

# --- part 4: several monitors -------------------------------------------------
echo
monitors=$("$F" list-monitors --json | jq length)
if ((monitors > 1)); then
  echo "Part 4 of 5: $monitors monitors."
  cat <<'EOF'
Try: focus-monitor and move-node-to-monitor (bind them or run fract focus-monitor right),
  alt-shift-tab to move a workspace to the other monitor,
  unplug a monitor and plug it back (its workspace should come back to it).
EOF
  pause "When you are done,"
  read -r -p "Anything that felt wrong with monitors? (one line, or Enter): " r4
  note "[owner] monitors: ${r4:-fine}"
else
  note "part 4 skipped: one monitor connected"
fi

# --- part 5: benchmark against AeroSpace --------------------------------------
echo
echo "Part 5 of 5: the same 120 commands against Fract, then AeroSpace."
if ! command -v aerospace >/dev/null; then
  note "the aerospace command is not on PATH; benchmark skipped"
elif ask "Run it? Windows jump around for a few seconds."; then
  SEQUENCE=("focus right" "focus left" "move right" "move left" "resize smart +50" "resize smart -50")
  bench() { # name pid command...
    local name=$1 pid=$2 cpu0 t0 t1 cpu1 c
    shift 2
    cpu0=$(cpu "$pid")
    t0=$(now)
    for _ in $(seq 20); do
      for c in "${SEQUENCE[@]}"; do
        # Word splitting of $c is wanted: "focus right" is two arguments.
        # shellcheck disable=SC2086
        "$@" $c >/dev/null 2>&1 || true
      done
    done
    t1=$(now)
    cpu1=$(cpu "$pid")
    note "$(awk -v n="$name" -v t0="$t0" -v t1="$t1" -v c0="$cpu0" -v c1="$cpu1" 'BEGIN {
      printf "%s: 120 commands in %.2f s (%.1f ms each, command line included); daemon CPU %.2f s\n",
        n, t1 - t0, (t1 - t0) * 1000 / 120, c1 - c0 }')"
  }
  idle() { # name pid
    local c0 c1
    c0=$(cpu "$2")
    sleep 30
    c1=$(cpu "$2")
    note "$(awk -v n="$1" -v a="$c0" -v b="$c1" 'BEGIN { printf "%s at rest: %.3f s CPU in 30 s (%.2f%%)\n", n, b - a, (b - a) / 30 * 100 }')"
  }
  FPID=$(daemon_pid)
  bench Fract "$FPID" "$F"
  echo "Measuring Fract at rest for 30 seconds; please do not touch anything."
  idle Fract "$FPID"
  "$F" enable off >/dev/null
  open -g -a AeroSpace
  for _ in $(seq 100); do aerospace list-workspaces --focused >/dev/null 2>&1 && break; sleep 0.1; done
  sleep 2
  APID=$(pgrep -x AeroSpace)
  bench AeroSpace "$APID" aerospace
  echo "Measuring AeroSpace at rest for 30 seconds; please do not touch anything."
  idle AeroSpace "$APID"
  note "memory: Fract $(memory "$FPID"), AeroSpace $(memory "$APID")"
fi

# --- summary -----------------------------------------------------------------
note "--- timing (Fract's own time per command, and the apps' write time) ---"
tail -n +"$((START + 1))" "$LOG" | awk '
  /timing: / && / took / { split($0, a, " took "); split(a[2], b, " "); fract += b[1]; n++; if (b[1] > fmax) fmax = b[1] }
  /frames written in / { split($0, a, "written in "); split(a[2], b, " "); w += b[1]; m++; if (b[1] > wmax) wmax = b[1] }
  END {
    if (n) printf "commands: %d, Fract time average %.3f ms, max %.3f ms\n", n, fract / n, fmax
    if (m) printf "frame writes: %d batches, average %.2f ms, max %.2f ms (time spent in the apps)\n", m, w / m, wmax
  }' | tee -a "$OUT"
note "--- daemon log, without timing lines (last 60) ---"
tail -n +"$((START + 1))" "$LOG" | grep -v "timing:" | tail -60 >>"$OUT"
"$F" audit | tee -a "$OUT" || true
echo
echo "Done. Every window is back on screen, AeroSpace runs again and Fract only watches."
echo "To use Fract every day instead: quit AeroSpace, run fract service install, and"
echo "set start-enabled = true in $CONFIG."
echo "Results: $OUT"
