#!/usr/bin/env bash
# Generate Node/Admin CAs, server/admin certificates, relay ticket signing
# keys, and an initialized SQLite database for a self-hosted Skein server.
#
# Usage:
#   deploy/scripts/gen-certs.sh --data-dir /var/lib/skein-server \
#     --server-name coord.example.com --server-name relay.example.com
#
# The script never prints private keys. Generated private key files are 0600.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DATA_DIR=""
REGION="local"
CIDR="10.88.0.0/24"
ROLE="signaling_and_relay"
FORCE=0
SERVER_NAMES=()
NETWORK_NAME="default"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --region) REGION="$2"; shift 2 ;;
    --cidr) CIDR="$2"; shift 2 ;;
    --role) ROLE="$2"; shift 2 ;;
    --network-name) NETWORK_NAME="$2"; shift 2 ;;
    --server-name) SERVER_NAMES+=("--server-name" "$2"); shift 2 ;;
    --force) FORCE=1; shift ;;
    -h|--help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$DATA_DIR" ]]; then
  echo "error: --data-dir is required" >&2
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

case "$ROLE" in
  signaling_only|signaling-only) ROLE_ARG="signaling-only" ;;
  signaling_and_relay|signaling-and-relay) ROLE_ARG="signaling-and-relay" ;;
  *)
    echo "error: --role must be signaling_only|signaling-and-relay" >&2
    exit 2
    ;;
esac

ARGS=(
  --json init
  --data-dir "$DATA_DIR"
  --region "$REGION"
  --role "$ROLE_ARG"
  --listen 0.0.0.0:7443
  --relay-listen 0.0.0.0:7444
  --admin-listen 127.0.0.1:7445
  --metrics-listen 127.0.0.1:9100
  --health-listen 127.0.0.1:8080
  --network-name "$NETWORK_NAME"
  --cidr "$CIDR"
)
if [[ ${#SERVER_NAMES[@]} -gt 0 ]]; then
  ARGS+=("${SERVER_NAMES[@]}")
fi
if [[ "$FORCE" -eq 1 ]]; then
  ARGS+=(--force)
fi

"$SKEIN_BIN" "${ARGS[@]}" >/dev/null

echo "Initialized Skein server data in $DATA_DIR"
echo "Files:"
for file in ca.crt ca.key admin-ca.crt admin-ca.key server.crt server.key \
            admin-server.crt admin-server.key admin.crt admin.key \
            ticket.pub ticket.key server.json server.db; do
  path="$DATA_DIR/$file"
  if [[ -e "$path" ]]; then
    if [[ -f "$path" ]]; then
      stat -c '  %a %n' "$path" 2>/dev/null || ls -l "$path"
    else
      echo "  $path"
    fi
  fi
done
echo
echo "Private key files must be readable only by the skein-server user (0600)."
echo "Next: edit server.json, configure advertise URLs, and start skein-server run --config <file>."
