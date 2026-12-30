#!/usr/bin/env bash
# Rotate one Skein server certificate family with automatic backups.
#
# Kinds:
#   server        Re-issue coordination/relay server certificate (hot-reloadable)
#   admin-server  Re-issue mTLS admin listener certificate
#   ticket        Generate a new relay ticket key; previous public key is kept
#                 as ticket.pub.prev for zero-downtime overlap
#   ca            Stage rollover Node/Admin CAs without replacing the active CA
#
# Examples:
#   deploy/scripts/rotate-certs.sh --config /etc/skein/server.json --kind server --reload
#   deploy/scripts/rotate-certs.sh --config /etc/skein/server.json --kind ticket --reload
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
CONFIG=""
KIND="server"
RELOAD=0
RELOAD_ARGS=()
EXTRA_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --config) CONFIG="$2"; shift 2 ;;
    --kind) KIND="$2"; shift 2 ;;
    --data-dir) EXTRA_ARGS+=("--data-dir" "$2"); shift 2 ;;
    --server-name) EXTRA_ARGS+=("--server-name" "$2"); shift 2 ;;
    --reload) RELOAD=1; shift ;;
    --admin-url) RELOAD_ARGS+=("--admin-url" "$2"); shift 2 ;;
    --admin-cert) RELOAD_ARGS+=("--admin-cert" "$2"); shift 2 ;;
    --admin-key) RELOAD_ARGS+=("--admin-key" "$2"); shift 2 ;;
    --admin-ca) RELOAD_ARGS+=("--admin-ca" "$2"); shift 2 ;;
    -h|--help)
      sed -n '2,14p' "$0"
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$CONFIG" ]]; then
  echo "error: --config is required" >&2
  exit 2
fi

SKEIN_BIN="${SKEIN_SERVER_BIN:-}"
if [[ -z "$SKEIN_BIN" ]]; then
  if [[ -x "$ROOT/target/release/skein-server" ]]; then
    SKEIN_BIN="$ROOT/target/release/skein-server"
  elif [[ -x "$ROOT/target/debug/skein-server" ]]; then
    SKEIN_BIN="$ROOT/target/debug/skein-server"
  else
    (cd "$ROOT" && cargo build --release -p skein-server --bin skein-server)
    SKEIN_BIN="$ROOT/target/release/skein-server"
  fi
fi

ROTATE_ARGS=(--json cert rotate --config "$CONFIG" --kind "$KIND")
if [[ ${#EXTRA_ARGS[@]} -gt 0 ]]; then
  ROTATE_ARGS+=("${EXTRA_ARGS[@]}")
fi
"$SKEIN_BIN" "${ROTATE_ARGS[@]}"

if [[ "$RELOAD" -eq 1 ]]; then
  echo "Reloading running instance(s)..." >&2
  "$SKEIN_BIN" --json reload --config "$CONFIG" "${RELOAD_ARGS[@]}"
fi

echo "Rotation complete. Backups are under the data directory's backups/ folder." >&2
echo "To roll back: stop the instance (or drain it), restore the backed-up files, and restart/reload." >&2
echo "CA rollover requires a dual-CA window; see docs/deployment.md before switching trust anchors." >&2
