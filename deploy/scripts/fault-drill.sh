#!/usr/bin/env bash
# Repeatable rolling-upgrade and single-instance failure drills for Skein M5.
#
# Usage:
#   PROFILE=debug deploy/scripts/fault-drill.sh > /tmp/skein-drill.json
#
# PROFILE defaults to release. Results are JSON printed to stdout.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PROFILE="${PROFILE:-release}"
TIMEOUT_S="${TIMEOUT_S:-30}"

CARGO_FLAGS=()
if [[ "$PROFILE" == "release" ]]; then
  CARGO_FLAGS+=(--release)
fi

cd "$ROOT"
echo "# skein M5 fault drill (profile=$PROFILE)" >&2

cargo run -q "${CARGO_FLAGS[@]}" -p skein-agent --example m5_drill -- \
  --scenario rolling \
  --timeout-s "$TIMEOUT_S"

cargo run -q "${CARGO_FLAGS[@]}" -p skein-agent --example m5_drill -- \
  --scenario failover \
  --timeout-s "$TIMEOUT_S"
