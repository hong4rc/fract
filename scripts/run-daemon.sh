#!/bin/bash
# Builds Fract, bundles it into dist/Fract.app (signed, so the Accessibility
# grant carries over), and restarts the daemon in the background. It never
# brings a window to the front.
#   scripts/run-daemon.sh            build, bundle, restart
#   scripts/run-daemon.sh --stop     stop the daemon
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="$ROOT/dist/Fract.app"
FRACT="$APP/Contents/MacOS/fract"
PATTERN="Fract.app/Contents/MacOS/fract daemon"

stop() {
  pkill -f "$PATTERN" 2>/dev/null || return 0
  for _ in $(seq 50); do pgrep -f "$PATTERN" >/dev/null || return 0; sleep 0.1; done
  echo "daemon did not stop; sending SIGKILL" >&2
  pkill -9 -f "$PATTERN" || true
}

if [[ ${1:-} == --stop ]]; then stop; echo "stopped"; exit 0; fi

(cd "$ROOT" && cargo build --release --quiet)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
"$ROOT/scripts/bundle.sh" "$ROOT/target/release/fract" "$VERSION" >/dev/null
stop
# -n: a new instance even if another bundle with the same id runs; -g: background.
open -n -g "$APP" --args daemon
for _ in $(seq 50); do "$FRACT" ping >/dev/null 2>&1 && break; sleep 0.1; done
"$FRACT" ping
echo "log: ~/Library/Logs/Fract/fract.log   cli: $FRACT"
