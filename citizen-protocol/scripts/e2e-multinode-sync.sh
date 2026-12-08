#!/usr/bin/env bash
# End-to-end multi-node sync test: permissioned 3-validator chain with a signed
# admission manifest, one read-only observer, a quorum-halting outage, and a
# validator rejoin.
set -uo pipefail

BIN="${BIN:-$PWD/target/debug/citizen-node}"
W="${W:-/tmp/citizen-e2e}"
NET="citizen-e2e"
BLOCK_MS=300
FAILED=0
export RUST_LOG="${RUST_LOG_OVERRIDE:-info}"

pass() { echo "PASS: $1"; }
fail() { echo "FAIL: $1"; FAILED=1; }
step() { echo; echo "=== $1 ==="; }

pkill -f "$W" 2>/dev/null || true
rm -rf "$W"; mkdir -p "$W"

# ---------- keys ----------
python3 - "$W" <<'PY'
import sys, json, os
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

workdir = sys.argv[1]
seeds = {
    "v1": 0x11, "v2": 0x22, "v3": 0x33,
    "observer": 0x44, "signer": 0x55, "rogue": 0x66,
}
keys = {}
for name, byte in seeds.items():
    sk = Ed25519PrivateKey.from_private_bytes(bytes([byte]) * 32)
    pub = sk.public_key().public_bytes(
        encoding=serialization.Encoding.Raw, format=serialization.PublicFormat.Raw
    )
    keys[name] = {"secret": (bytes([byte]) * 32).hex(), "public": pub.hex()}
    with open(os.path.join(workdir, f"{name}.pem"), "wb") as fh:
        fh.write(sk.private_bytes(
            encoding=serialization.Encoding.PEM,
            format=serialization.PrivateFormat.PKCS8,
            encryption_algorithm=serialization.NoEncryption(),
        ))
json.dump(keys, open(os.path.join(workdir, "keys.json"), "w"), indent=2)
PY

key() { python3 -c "import json,sys;print(json.load(open('$W/keys.json'))['$1']['$2'])"; }
V1_SECRET=$(key v1 secret); V1_PUB=$(key v1 public)
V2_SECRET=$(key v2 secret); V2_PUB=$(key v2 public)
V3_SECRET=$(key v3 secret); V3_PUB=$(key v3 public)
OBS_SECRET=$(key observer secret); OBS_PUB=$(key observer public)
SIGNER_PUB=$(key signer public)
ROGUE_PUB=$(key rogue public)

port() { case "$1" in v1) echo 19401;; v2) echo 19402;; v3) echo 19403;; observer) echo 19404;; esac; }
api() { case "$1" in v1) echo 18401;; v2) echo 18402;; v3) echo 18403;; observer) echo 18404;; esac; }
secret_for() { case "$1" in v1) echo "$V1_SECRET";; v2) echo "$V2_SECRET";; v3) echo "$V3_SECRET";; observer) echo "$OBS_SECRET";; esac; }
pub_for() { case "$1" in v1) echo "$V1_PUB";; v2) echo "$V2_PUB";; v3) echo "$V3_PUB";; observer) echo "$OBS_PUB";; esac; }

# ---------- phase 1: founding node mints genesis ----------
step "phase 1: mint genesis on v1"
mkdir -p "$W/v1"
cat > "$W/v1/node.toml" <<EOF
validator_id = "validator-1"
block_time_millis = $BLOCK_MS
api_port = $(api v1)
bind_addr = "127.0.0.1:$(port v1)"
data_dir = "$W/v1/data"
manifest_enforce = false
network_id = "$NET"
signing_key_hex = "$V1_SECRET"
[[validators]]
validator_id = "validator-1"
public_key = "$V1_PUB"
EOF
timeout 2 "$BIN" "$W/v1/node.toml" > "$W/v1-mint.log" 2>&1
"$BIN" export-genesis "$W/v1/node.toml" --out "$W/genesis.json" > "$W/genesis.out" 2>&1 \
  && pass "genesis exported" || { fail "genesis export"; cat "$W/genesis.out"; exit 1; }

# ---------- phase 2: sign the admission manifest ----------
step "phase 2: sign admission manifest"
python3 - "$W" <<PY
import json, sys, time
workdir = sys.argv[1]
keys = json.load(open(f"{workdir}/keys.json"))
genesis = json.load(open(f"{workdir}/genesis.json"))
payload = {
    "network_id": "$NET",
    "genesis_hash": genesis["genesis_hash"],
    "boot_nodes": [f"127.0.0.1:{$(port v1)}"],
    "validator_allowlist": [
        {"validator_id": "validator-1", "public_key": keys["v1"]["public"]},
        {"validator_id": "validator-2", "public_key": keys["v2"]["public"]},
        {"validator_id": "validator-3", "public_key": keys["v3"]["public"]},
    ],
    "issued_at": int(time.time()),
    "version": 1,
    "manifest_id": "e2e-manifest-1",
}
json.dump(payload, open(f"{workdir}/manifest.payload.json", "w"), indent=2)
PY
bash scripts/generate_signed_manifest.sh \
  --payload "$W/manifest.payload.json" \
  --private-key "$W/signer.pem" \
  --key-id "$SIGNER_PUB" \
  --output "$W/signed-manifest.json" > "$W/manifest.out" 2>&1 \
  && pass "manifest signed by trusted key" || { fail "manifest signing"; cat "$W/manifest.out"; }

# ---------- phase 3: start the permissioned cluster ----------
step "phase 3: start 3 manifest-enforced validators"
write_validator_config() {
  local name="$1" vid="$2"
  mkdir -p "$W/$name"
  {
    echo "validator_id = \"$vid\""
    echo "block_time_millis = $BLOCK_MS"
    echo "api_port = $(api "$name")"
    echo "bind_addr = \"127.0.0.1:$(port "$name")\""
    echo "data_dir = \"$W/$name/data\""
    echo "manifest_enforce = true"
    echo "manifest_path = \"$W/signed-manifest.json\""
    echo "genesis_source = \"$W/genesis.json\""
    echo "network_id = \"$NET\""
    echo "signing_key_hex = \"$(secret_for "$name")\""
    echo "[[observers]]"
    echo "validator_id = \"observer-ph\""
    echo "public_key = \"$OBS_PUB\""
    for peer in v1 v2 v3 observer; do
      [ "$peer" = "$name" ] && continue
      echo "[[peers]]"
      if [ "$peer" = "observer" ]; then echo "validator_id = \"observer-ph\""; else echo "validator_id = \"validator-${peer#v}\""; fi
      echo "address = \"127.0.0.1:$(port "$peer")\""
    done
  } > "$W/$name/node.toml"
}
write_validator_config v1 validator-1
write_validator_config v2 validator-2
write_validator_config v3 validator-3

export CITIZEN_MANIFEST_ACTIVE_KEYS="$SIGNER_PUB"
for name in v1 v2 v3; do
  "$BIN" "$W/$name/node.toml" > "$W/$name.log" 2>&1 &
done
sleep 5

height() { grep -c "block finalized" "$W/$1.log" 2>/dev/null; }
last_h() {
  local value
  value=$(sed 's/\x1b\[[0-9;]*m//g' "$W/$1.log" 2>/dev/null \
    | grep "block finalized" | tail -1 | grep -o 'height=[0-9]*' | cut -d= -f2)
  echo "${value:-0}"
}

for name in v1 v2 v3; do
  if grep -q "admission preflight failed" "$W/$name.log"; then
    fail "$name preflight: $(grep 'admission preflight failed' "$W/$name.log" | tail -1)"
  elif [ "$(height "$name")" -gt 3 ]; then
    pass "$name is finalizing blocks ($(height "$name") blocks)"
  else
    fail "$name did not finalize blocks"
  fi
done

# ---------- phase 4: observer syncs without being a validator ----------
step "phase 4: observer (outside the manifest allowlist) follows the chain"
if [ "${WITH_OBSERVER:-1}" = "0" ]; then
  echo "SKIP: observer disabled by WITH_OBSERVER=0"
else
mkdir -p "$W/observer"
cat > "$W/observer/node.toml" <<EOF
node_role = "observer"
validator_id = "observer-ph"
api_port = $(api observer)
bind_addr = "127.0.0.1:$(port observer)"
data_dir = "$W/observer/data"
manifest_enforce = true
manifest_path = "$W/signed-manifest.json"
genesis_source = "$W/genesis.json"
network_id = "$NET"
signing_key_hex = "$OBS_SECRET"
[[validators]]
validator_id = "validator-1"
public_key = "$V1_PUB"
[[validators]]
validator_id = "validator-2"
public_key = "$V2_PUB"
[[validators]]
validator_id = "validator-3"
public_key = "$V3_PUB"
[[peers]]
validator_id = "validator-1"
address = "127.0.0.1:$(port v1)"
[[peers]]
validator_id = "validator-2"
address = "127.0.0.1:$(port v2)"
[[peers]]
validator_id = "validator-3"
address = "127.0.0.1:$(port v3)"
EOF
"$BIN" "$W/observer/node.toml" > "$W/observer.log" 2>&1 &
sleep 5
OBS_APPLIED=$(grep -c "observer applied block" "$W/observer.log" || true)
if [ "$OBS_APPLIED" -gt 3 ]; then
  pass "observer applied $OBS_APPLIED blocks without validator weight"
else
  fail "observer did not sync (applied=$OBS_APPLIED)"
  tail -5 "$W/observer.log"
fi
if grep -q "observer rejected broadcast block\|rejected by admission" "$W/observer.log"; then
  fail "observer hit admission rejection: $(grep 'rejected' "$W/observer.log" | tail -1)"
fi
fi

# ---------- phase 5: quorum loss halts finality ----------
step "phase 5: kill one validator (quorum is 3 of 3)"
BEFORE=$(height v1)
pkill -f "$W/v3/node.toml" 2>/dev/null
sleep 4
AFTER=$(height v1)
if [ "$AFTER" -le $((BEFORE + 2)) ]; then
  pass "finality halted with 2 of 3 validators (height $BEFORE -> $AFTER)"
else
  fail "chain kept committing without quorum ($BEFORE -> $AFTER)"
fi

# ---------- phase 6: restarted validator catches up ----------
step "phase 6: restart v3 and expect catch-up"
"$BIN" "$W/v3/node.toml" > "$W/v3-rejoin.log" 2>&1 &
sleep 6
V1_HEIGHT=$(last_h v1)
V3_HEIGHT=$(last_h v3-rejoin)
SYNCED=$(grep -c "sync response applied" "$W/v3-rejoin.log" || true)
if [ "$V3_HEIGHT" -ge $((V1_HEIGHT - 2)) ] && [ "$V3_HEIGHT" -gt 0 ]; then
  pass "v3 caught up (v1=$V1_HEIGHT v3=$V3_HEIGHT, sync batches=$SYNCED)"
else
  fail "v3 did not catch up (v1=$V1_HEIGHT v3=$V3_HEIGHT)"
fi

# ---------- phase 7: untrusted manifest signer is refused ----------
step "phase 7: rogue manifest signer must be refused"
bash scripts/generate_signed_manifest.sh \
  --payload "$W/manifest.payload.json" \
  --private-key "$W/rogue.pem" \
  --key-id "$ROGUE_PUB" \
  --output "$W/rogue-manifest.json" > /dev/null 2>&1
mkdir -p "$W/rogue"
sed -e "s#$W/signed-manifest.json#$W/rogue-manifest.json#" \
    -e "s#\"127.0.0.1:$(port v1)\"#\"127.0.0.1:19499\"#" \
    -e "s#\"$W/v1/data\"#\"$W/rogue/data\"#" \
    -e "s#validator_id = \"validator-1\"#validator_id = \"validator-9\"#" \
    -e "s#$V1_PUB#$V1_PUB#" \
    "$W/v1/node.toml" > "$W/rogue/node.toml"
timeout 5 env CITIZEN_MANIFEST_ACTIVE_KEYS="$SIGNER_PUB" \
  "$BIN" "$W/rogue/node.toml" > "$W/rogue.log" 2>&1
if grep -qE "UntrustedManifestKey|missing a valid active-key signature|admission preflight failed" "$W/rogue.log"; then
  pass "rogue-signed manifest rejected"
else
  fail "rogue-signed manifest was accepted"
  tail -5 "$W/rogue.log"
fi

# ---------- teardown ----------
pkill -f "$W/v1/node.toml" 2>/dev/null
pkill -f "$W/v2/node.toml" 2>/dev/null
pkill -f "$W/v3/node.toml" 2>/dev/null
pkill -f "$W/observer/node.toml" 2>/dev/null

echo
if [ "$FAILED" -eq 0 ]; then
  echo "E2E RESULT: PASS (logs in $W)"
  exit 0
else
  echo "E2E RESULT: FAIL (logs in $W)"
  exit 1
fi
