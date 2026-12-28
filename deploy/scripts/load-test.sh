#!/usr/bin/env bash
# Repeatable load / quota benchmark harness for Skein M5.
#
# Usage:
#   PROFILE=debug NODE_PAIRS=2 PACKETS=64 PACKET_BYTES=4096 QUOTA_KIB=64 \
#     deploy/scripts/load-test.sh > /tmp/skein-load.json
#
# PROFILE defaults to release. Results are JSON printed to stdout.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PROFILE="${PROFILE:-release}"
NODE_PAIRS="${NODE_PAIRS:-2}"
PACKETS="${PACKETS:-64}"
PACKET_BYTES="${PACKET_BYTES:-4096}"
QUOTA_KIB="${QUOTA_KIB:-64}"
TIMEOUT_S="${TIMEOUT_S:-30}"

CARGO_FLAGS=()
if [[ "$PROFILE" == "release" ]]; then
  CARGO_FLAGS+=(--release)
fi

cd "$ROOT"
echo "# skein M5 load benchmark (profile=$PROFILE node_pairs=$NODE_PAIRS packets=$PACKETS packet_bytes=$PACKET_BYTES quota_kib=$QUOTA_KIB)" >&2

echo '{"scenario":"load"}' >/dev/null
cargo run -q "${CARGO_FLAGS[@]}" -p skein-agent --example m5_drill -- \
  --scenario load \
  --node-pairs "$NODE_PAIRS" \
  --packets "$PACKETS" \
  --packet-bytes "$PACKET_BYTES" \
  --quota-kib "$QUOTA_KIB" \
  --timeout-s "$TIMEOUT_S"

cargo run -q "${CARGO_FLAGS[@]}" -p skein-agent --example m5_drill -- \
  --scenario quota \
  --packets "$PACKETS" \
  --packet-bytes "$PACKET_BYTES" \
  --quota-kib "$QUOTA_KIB" \
  --timeout-s "$TIMEOUT_S"
