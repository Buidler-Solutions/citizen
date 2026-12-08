#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"

rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true

cd "${REPO_ROOT}/citizen-protocol"
cargo build --release --target wasm32-unknown-unknown -p citizen-pq-wasm

mkdir -p "${REPO_ROOT}/wallet/mobile/assets/pq"
cp target/wasm32-unknown-unknown/release/citizen_pq_wasm.wasm \
  "${REPO_ROOT}/wallet/mobile/assets/pq/citizen_pq_wasm.wasm"

echo "Updated ${REPO_ROOT}/wallet/mobile/assets/pq/citizen_pq_wasm.wasm"
