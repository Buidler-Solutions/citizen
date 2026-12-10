#!/usr/bin/env bash
# Starts a three-validator triolet that is reachable from other machines on a
# LAN with no internet access. Validators bind 0.0.0.0 and dial each other by
# the LAN address; peers always listen on both QUIC (UDP) and TLS over TCP on
# the same port, so a network that filters UDP still syncs.
#
# Usage:
#   scripts/run_triolet_lan.sh [--transport auto|quic|tcp] [--ip <lan-address>]
#
# --transport tcp forces TCP-only dialling (for UDP-blocked networks); the
# default `auto` dials QUIC first and falls back to TCP.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo is required" >&2; exit 1
fi
if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required" >&2; exit 1
fi

detect_lan_ip() {
  if command -v ipconfig >/dev/null 2>&1; then
    local addr
    addr="$(ipconfig getifaddr en0 2>/dev/null || ipconfig getifaddr en1 2>/dev/null || true)"
    if [[ -n "$addr" ]]; then echo "$addr"; return; fi
  fi
  if command -v hostname >/dev/null 2>&1; then
    local addr
    addr="$(hostname -I 2>/dev/null | awk '{print $1}')"
    if [[ -n "$addr" ]]; then echo "$addr"; return; fi
  fi
  echo "127.0.0.1"
}

TRANSPORT="auto"
LAN_IP=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --transport) TRANSPORT="${2:?--transport needs a value}"; shift 2 ;;
    --ip) LAN_IP="${2:?--ip needs a value}"; shift 2 ;;
    -h|--help)
      echo "usage: $0 [--transport auto|quic|tcp] [--ip <lan-address>]"
      exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 1 ;;
  esac
done
case "$TRANSPORT" in
  auto|quic|tcp) ;;
  *) echo "--transport must be auto, quic, or tcp" >&2; exit 1 ;;
esac

if [[ -z "$LAN_IP" ]]; then
  LAN_IP="$(detect_lan_ip)"
fi
if [[ "$LAN_IP" == "127.0.0.1" ]]; then
  echo "[triolet-lan] warning: no LAN address detected; peers will use loopback" >&2
fi

if [[ ! -f config/localnet/certs/ca.der ]]; then
  echo "[triolet-lan] generating ML-DSA-65 QUIC certs"
  scripts/generate_localnet_quic_certs.sh
fi

echo "[triolet-lan] building citizen-node"
cargo build -p citizen-node >/dev/null
node_bin="$ROOT_DIR/target/debug/citizen-node"

CFG_DIR="data/lan-configs"
mkdir -p "$CFG_DIR"

configs=(
  "config/triolet/validator-alpha.toml"
  "config/triolet/validator-beta.toml"
  "config/triolet/validator-gamma.toml"
)

pids=()
api_ports=()
names=()
for cfg in "${configs[@]}"; do
  name="$(basename "$cfg" .toml)"
  out="${CFG_DIR}/${name}.toml"
  api_port="$(awk -F'= ' '/^api_port/ { gsub(/ /, "", $2); print $2; exit }' "$cfg")"
  quic_port="$(awk -F'"' '/^bind_addr/ { split($2, parts, ":"); print parts[2]; exit }' "$cfg")"
  python3 - "$cfg" "$out" "$LAN_IP" "$TRANSPORT" "$name" <<'PY'
import pathlib
import re
import sys

src, out, lan_ip, transport, name = sys.argv[1:6]
text = pathlib.Path(src).read_text()
text = re.sub(r'^bind_addr = "127\.0\.0\.1:(\d+)"', r'bind_addr = "0.0.0.0:\1"', text, flags=re.M)
text = re.sub(r'^address = "127\.0\.0\.1:(\d+)"', rf'address = "{lan_ip}:\1"', text, flags=re.M)
text = re.sub(r'^data_dir = ".*"', f'data_dir = "data/lan-triolet-{name}"', text, count=1, flags=re.M)
if 'transport =' not in text:
    text = f'transport = "{transport}"\n' + text
pathlib.Path(out).write_text(text)
PY
  if [[ -z "$api_port" || -z "$quic_port" ]]; then
    echo "failed to read api/bind ports from ${cfg}" >&2; exit 1
  fi
  api_ports+=("$api_port")
  names+=("$name")
done

cleanup() {
  echo "[triolet-lan] shutting down nodes"
  for pid in "${pids[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
}
trap cleanup SIGINT SIGTERM

for i in "${!names[@]}"; do
  name="${names[$i]}"
  log_file="data/lan-triolet-${name}.log"
  echo "[triolet-lan] starting ${name} (transport=${TRANSPORT}, LAN ${LAN_IP}) → ${log_file}"
  RUST_LOG=info "$node_bin" "${CFG_DIR}/${name}.toml" >"${log_file}" 2>&1 &
  pids+=("$!")
done

for i in "${!api_ports[@]}"; do
  port="${api_ports[$i]}"
  name="${names[$i]}"
  ready=0
  for _ in $(seq 1 30); do
    if curl -fsS "http://127.0.0.1:${port}/health" >/dev/null 2>&1; then
      ready=1; break
    fi
    sleep 1
  done
  if [[ "$ready" -ne 1 ]]; then
    echo "[triolet-lan] ${name} failed health checks on port ${port}" >&2
    tail -n 80 "data/lan-triolet-${name}.log" >&2 || true
    cleanup; exit 1
  fi
done

echo "[triolet-lan] all 3 nodes healthy; peers reachable at ${LAN_IP} on ports: ${api_ports[*]}"
echo "[triolet-lan] transport=${TRANSPORT}; QUIC (UDP) and TLS/TCP share each peer port"
echo "[triolet-lan] press Ctrl+C to stop"
wait
