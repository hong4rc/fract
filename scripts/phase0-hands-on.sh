#!/bin/bash
# The two platform checks that need a person at the keyboard. Run it when you
# have five minutes and nothing else to type:
#   bash scripts/phase0-hands-on.sh
# Part 1 listens for a test shortcut (it swallows only that shortcut).
# Part 2 opens three throwaway test windows, moves them, parks them in the
# bottom-right corner and restores them. It needs AeroSpace stopped.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="$ROOT/dist/FractSpike.app"
LOG="$HOME/Library/Logs/fract-spike.log"
TARGET="$ROOT/spikes/phase0/target/release"

echo "Building the spike..."
(cd "$ROOT/spikes/phase0" && cargo build --release --quiet)
APP="$APP" "$ROOT/scripts/bundle.sh" "$TARGET/fract" >/dev/null
: >"$LOG"

pause() { read -r -p "$1 Then press Enter here. " _; }

echo
echo "Part 1 of 2: the test shortcut is Control + Option + Command + Shift + J."
echo "Nothing visible happens when you press it; Fract swallows it and logs it."
open -n -g "$APP" --args tap --secs 600
sleep 1
pause "1) Press the shortcut once using only the LEFT modifier keys."
pause "2) Press it once using only the RIGHT modifier keys."
pause "3) Click into a password field (for example a browser login page), press the shortcut there, come back."
pkill -f "FractSpike.app/Contents/MacOS/fract tap" || true

echo
echo "Part 2 of 2: moves three test windows (none of your own windows)."
if pgrep -xq AeroSpace; then
  read -r -p "AeroSpace is running. Quit it now and press Enter, or type s to skip part 2: " answer
  if [[ $answer == s ]]; then SKIP=1; elif pgrep -xq AeroSpace; then echo "AeroSpace still runs; skipping part 2."; SKIP=1; fi
fi
if [[ -z ${SKIP:-} ]]; then
  "$TARGET/testwin" 3 >/dev/null &
  TESTWIN=$!
  sleep 2
  echo "Timing frame writes (the test windows will jump around for a second)..."
  open -n -W -g "$APP" --args frame --pid "$TESTWIN" --rounds 10
  echo "Parking: watch the BOTTOM-RIGHT corner of the screen for 5 seconds."
  echo "Note whether any sliver of the test windows stays visible there."
  open -n -W -g "$APP" --args park --pid "$TESTWIN" --hold 5
  kill "$TESTWIN" 2>/dev/null || true
  read -r -p "Did a sliver stay visible in the corner? (y/n): " sliver
  echo "[owner] sliver visible: $sliver" >>"$LOG"
  read -r -p "Start AeroSpace again now? (Y/n): " again
  [[ $again == n ]] || open -g -a AeroSpace
fi

echo
echo "Results (also kept in $LOG):"
cat "$LOG"
