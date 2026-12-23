#!/bin/bash
# Builds Fract, bundles it into dist/Fract.app (signed, so the Accessibility
# grant carries over), and restarts the daemon in the background. It never
# brings a window to the front.
#   scripts/run-daemon.sh                       build, bundle, restart
#   scripts/run-daemon.sh --stop                stop the daemon
#   scripts/run-daemon.sh -- <daemon options>   restart with options, for
#                                               example -- --timing --config <file>
# FRACT_APP=<path>/Fract.app runs that bundle as it is, without building (the
# signed release, before it is published).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP=${FRACT_APP:-"$ROOT/dist/Fract.app"}
FRACT="$APP/Contents/MacOS/fract"
PATTERN="Fract.app/Contents/MacOS/fract daemon"

# SIGTERM: the daemon brings every parked window back before it quits.
stop() {
  pkill -f "$PATTERN" 2>/dev/null || return 0
  for _ in $(seq 50); do pgrep -f "$PATTERN" >/dev/null || return 0; sleep 0.1; done
  echo "daemon did not stop; sending SIGKILL" >&2
  pkill -9 -f "$PATTERN" || true
}

if [[ ${1:-} == --stop ]]; then stop; echo "stopped"; exit 0; fi
[[ ${1:-} == -- ]] && shift

SERVICE="gui/$(id -u)/dev.fract.Fract"
if (($# > 0)) && launchctl print "$SERVICE" >/dev/null 2>&1; then
  echo "refusing to start: the launchd service $SERVICE is loaded and would ignore the options $*." >&2
  echo "Unload it first (launchctl bootout $SERVICE) and bootstrap it again afterwards." >&2
  exit 1
fi

if [[ -z ${FRACT_APP:-} ]]; then
  (cd "$ROOT" && cargo build --release --quiet)
  VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
  "$ROOT/scripts/bundle.sh" "$ROOT/target/release/fract" "$VERSION" >/dev/null
fi
if launchctl print "$SERVICE" >/dev/null 2>&1; then
  # Installed with fract service install: launchd owns the daemon.
  # A clean quit first (windows come back), then launchd starts the new build.
  "$FRACT" quit >/dev/null 2>&1 || true
  for _ in $(seq 50); do pgrep -f "$PATTERN" >/dev/null || break; sleep 0.1; done
  launchctl kickstart "$SERVICE"
else
  stop
  # -n: a new instance even if another bundle with the same id runs; -g: background.
  open -n -g "$APP" --args daemon "$@"
fi
for _ in $(seq 50); do "$FRACT" ping >/dev/null 2>&1 && break; sleep 0.1; done
"$FRACT" ping
echo "log: ~/Library/Logs/Fract/fract.log   cli: $FRACT"
