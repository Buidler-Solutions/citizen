#!/usr/bin/env bash
# Generates the localnet QUIC certificate chain with ML-DSA-65 (FIPS 204).
#
# The transport negotiates the hybrid X25519MLKEM768 key exchange through
# rustls and aws-lc-rs; using ML-DSA-65 certificates for the CA and the leaf
# means certificate authentication is post-quantum too, so no classical
# signature algorithm remains in the TLS 1.3 handshake.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CERT_DIR="${ROOT_DIR}/config/localnet/certs"
FRESH=0

if [[ "${1:-}" == "--fresh" ]]; then
  FRESH=1
fi

if [[ "$FRESH" -eq 1 ]]; then
  rm -rf "$CERT_DIR"
fi

if [[ -f "${CERT_DIR}/ca.der" && -f "${CERT_DIR}/ca.key.der" && "$FRESH" -eq 0 ]]; then
  echo "[localnet-certs] existing ML-DSA-65 CA/material found in ${CERT_DIR}; skipping regeneration"
  exit 0
fi

echo "[localnet-certs] generating fresh ML-DSA-65 localnet CA and validator certificates"
if [[ "$FRESH" -eq 1 ]]; then
  (cd "$ROOT_DIR" && cargo run -q -p citizen-pq-certgen -- localnet --out "$CERT_DIR" --fresh)
else
  (cd "$ROOT_DIR" && cargo run -q -p citizen-pq-certgen -- localnet --out "$CERT_DIR")
fi

# The node reads DER only; drop the PEM copies the tool writes for inspection.
rm -f "${CERT_DIR}"/*.crt
echo "[localnet-certs] certificates written to ${CERT_DIR}"
