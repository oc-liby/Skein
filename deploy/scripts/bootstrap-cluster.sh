#!/usr/bin/env bash
# Generate a multi-instance Skein configuration for deploy/docker/compose.yaml.
#
# Writes:
#   <out>/data/{ca.crt,ca.key,server.crt,server.key,admin*,ticket*,server.db}
#   <out>/config/{coord-a,coord-b,relay-a,relay-b}.json
#
# Modes:
#   loopback (default)  advertise 127.0.0.1 host-mapped ports from compose.yaml
#   domain              advertise quic://<name>.<domain>:7443/7444
#
# The shared data directory is mounted into containers at /var/lib/skein-server.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${SKEIN_CLUSTER_DIR:-$ROOT/deploy/docker}"
MODE="${SKEIN_CLUSTER_MODE:-loopback}"
DOMAIN="${SKEIN_DOMAIN:-example.com}"
CIDR="${SKEIN_CIDR:-10.88.0.0/24}"
CONTAINER_DATA_DIR="${SKEIN_CONTAINER_DATA_DIR:-/var/lib/skein-server}"
REGION_A="region-a"
REGION_B="region-b"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --mode) MODE="$2"; shift 2 ;;
    --domain) DOMAIN="$2"; shift 2 ;;
    --cidr) CIDR="$2"; shift 2 ;;
    --container-data-dir) CONTAINER_DATA_DIR="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,16p' "$0"
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required" >&2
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

DATA_DIR="$OUT/data"
CONFIG_DIR="$OUT/config"
mkdir -p "$DATA_DIR" "$CONFIG_DIR"

if [[ "$MODE" == "loopback" ]]; then
  COORD_A_URL="quic://127.0.0.1:17443"
  COORD_B_URL="quic://127.0.0.1:27443"
  RELAY_A_URL="quic://127.0.0.1:17444"
  RELAY_B_URL="quic://127.0.0.1:27444"
  DOMAIN_ARGS=(--server-name localhost)
else
  COORD_A_URL="quic://coord-a.${DOMAIN}:7443"
  COORD_B_URL="quic://coord-b.${DOMAIN}:7443"
  RELAY_A_URL="quic://relay-a.${DOMAIN}:7444"
  RELAY_B_URL="quic://relay-b.${DOMAIN}:7444"
  DOMAIN_ARGS=(
    --server-name "coord-a.${DOMAIN}"
    --server-name "coord-b.${DOMAIN}"
    --server-name "relay-a.${DOMAIN}"
    --server-name "relay-b.${DOMAIN}"
  )
fi

if [[ ! -f "$DATA_DIR/ca.key" ]]; then
  "$SKEIN_BIN" --json init \
    --data-dir "$DATA_DIR" \
    --region "$REGION_A" \
    --role signaling-only \
    --listen 0.0.0.0:7443 \
    --admin-listen 127.0.0.1:7445 \
    --metrics-listen 127.0.0.1:9100 \
    --health-listen 127.0.0.1:8080 \
    --network-name "skein-cluster" \
    --cidr "$CIDR" \
    "${DOMAIN_ARGS[@]}" >/dev/null
fi

BASE="$DATA_DIR/server.json"

make_coord() {
  local name="$1" region="$2" advertise="$3"
  jq \
    --arg data "$CONTAINER_DATA_DIR" \
    --arg id "coord-$name" \
    --arg region "$region" \
    --arg advertise "$advertise" \
    --arg relay_a "$RELAY_A_URL" \
    --arg relay_b "$RELAY_B_URL" \
    --arg region_a "$REGION_A" \
    --arg region_b "$REGION_B" \
    '
      .region = $region
      | .role = "signaling_only"
      | .relay = null
      | .data_dir = $data
      | .coordination.listen = "0.0.0.0:7443"
      | .coordination.tls.cert_file = ($data + "/server.crt")
      | .coordination.tls.key_file = ($data + "/server.key")
      | .coordination.tls.client_ca_file = ($data + "/ca.crt")
      | del(.coordination.tls.client_ca_previous_file)
      | .observability.metrics_listen = "0.0.0.0:9100"
      | .observability.health_listen = "0.0.0.0:8080"
      | .observability.allow_non_loopback_management = true
      | .observability.otlp_endpoint = null
      | .rollout.instance_id = $id
      | .rollout.admin_listen = "0.0.0.0:7445"
      | .rollout.advertise_coordination_url = $advertise
      | .rollout.hot_reload = true
      | .rollout.drain_timeout_s = 300
      | .rollout.canary = false
      | .rollout.canary_traffic_percent = 0
      | .shared_state.backend = "sqlite"
      | .shared_state.instance_heartbeat_s = 5
      | .shared_state.instance_ttl_s = 15
      | .relays = [
          {
            "relay_id": "relay-a",
            "region": $region_a,
            "url": $relay_a,
            "max_sessions": 10000,
            "weight": 100,
            "priority": 100,
            "enabled": true
          },
          {
            "relay_id": "relay-b",
            "region": $region_b,
            "url": $relay_b,
            "max_sessions": 10000,
            "weight": 100,
            "priority": 100,
            "enabled": true
          }
        ]
    ' "$BASE" > "$CONFIG_DIR/coord-$name.json"
}

make_relay() {
  local name="$1" region="$2" advertise="$3"
  jq \
    --arg data "$CONTAINER_DATA_DIR" \
    --arg id "relay-$name" \
    --arg region "$region" \
    --arg advertise "$advertise" \
    '
      .region = $region
      | .role = "signaling_and_relay"
      | .data_dir = $data
      | .coordination.listen = "0.0.0.0:7443"
      | .coordination.tls.cert_file = ($data + "/server.crt")
      | .coordination.tls.key_file = ($data + "/server.key")
      | .coordination.tls.client_ca_file = ($data + "/ca.crt")
      | del(.coordination.tls.client_ca_previous_file)
      | .relay = {
          "listen": "0.0.0.0:7444",
          "advertise_url": $advertise,
          "relay_id": $id,
          "max_sessions": 10000,
          "tls": {
            "cert_file": ($data + "/server.crt"),
            "key_file": ($data + "/server.key"),
            "client_ca_file": ($data + "/ca.crt")
          },
          "ticket_public_key_file": ($data + "/ticket.pub"),
          "ticket_public_key_previous_file": null,
          "region": $region,
          "weight": 100,
          "priority": 100
        }
      | .relays = []
      | .observability.metrics_listen = "0.0.0.0:9100"
      | .observability.health_listen = "0.0.0.0:8080"
      | .observability.allow_non_loopback_management = true
      | .observability.otlp_endpoint = null
      | .rollout.instance_id = $id
      | .rollout.admin_listen = "0.0.0.0:7445"
      | .rollout.advertise_coordination_url = null
      | .rollout.hot_reload = true
      | .rollout.drain_timeout_s = 300
      | .rollout.canary = false
      | .rollout.canary_traffic_percent = 0
      | .shared_state.backend = "sqlite"
      | .shared_state.instance_heartbeat_s = 5
      | .shared_state.instance_ttl_s = 15
    ' "$BASE" > "$CONFIG_DIR/relay-$name.json"
}

make_coord a "$REGION_A" "$COORD_A_URL"
make_coord b "$REGION_B" "$COORD_B_URL"
make_relay a "$REGION_A" "$RELAY_A_URL"
make_relay b "$REGION_B" "$RELAY_B_URL"

echo "Generated cluster material under $OUT"
echo "  data:   $DATA_DIR"
echo "  config: $CONFIG_DIR (coord-a, coord-b, relay-a, relay-b)"
echo "  mode:   $MODE (coord A: $COORD_A_URL, coord B: $COORD_B_URL)"
echo "  relays: A: $RELAY_A_URL, B: $RELAY_B_URL"
echo
echo "Next: docker compose -f deploy/docker/compose.yaml build && docker compose -f deploy/docker/compose.yaml up -d"
echo "For real external clients adjust the advertise URLs and port mappings in config/*.json."
