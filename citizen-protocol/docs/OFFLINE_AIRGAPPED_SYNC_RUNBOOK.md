# Offline / Air-Gapped Block Sync Runbook

Status: implemented in the current workspace (`crates/node/src/offline_sync.rs`, `citizen-node export-blocks|import-blocks`).

## Why

Node-to-node sync uses QUIC over UDP (`citizen-network`). When the internet is down,
WAN peers are unreachable, or the deployment is deliberately air-gapped, a node can
still advance by importing verifiable block bundles from local storage.

A bundle is plain JSON containing real blocks, including their quorum commit proofs,
so the importing node re-verifies everything instead of trusting the carrier.

## Guarantees on import

Every block is applied through `Ledger::apply_block`, which enforces:

- commit proof: aggregated Ed25519 signatures from admitted validators over the header hash
  (genesis is the only block exempt from requiring signatures);
- chain link: `header.prev_hash` must equal the hash of the block at `height - 1`;
- namespace rules, signatures, consent, builder-credit and privacy policies per entry.

Additional bundle-level checks:

- `format` must be `citizen-offline-block-bundle/v1`;
- `genesis_hash` must match the local genesis (a bundle from another chain is rejected);
- blocks must be contiguous; blocks at or below the local tip are skipped (import is idempotent);
- after import, the block at `to_height` must hash to the bundle's `tip_hash`.

## Prerequisites

- **Same genesis.** Both nodes must share the same genesis block.
- **Known validators.** Commit proofs are verified against the importing node's key registry,
  which is populated from `[[validators]]` entries in `node.toml` and from the persisted
  validator-set snapshot in the data directory. If the importing node has never seen the
  signing validators, the import fails with `missing validator: <id>` (or
  `invalid signature from <id>` if a stale key is configured). Add the validator public keys
  to `[[validators]]` and retry.
- **Stable signing keys.** A validator that runs without `signing_key_hex` now persists a
  generated key at `<data_dir>/signing-key.hex` and reuses it. Do not delete that file: a
  rotated key invalidates every commit proof the node already signed.
- **API submissions must be consensus-backed.** Keep `api_local_finalize_mode` at its default
  (`false`) on any node that participates in a shared chain. With local finalization enabled
  the node mints unsigned `local-dev-finality` blocks, and those are correctly rejected by
  peers and by bundle import.

## Observer nodes (read-only replicas)

An observer keeps a full copy of the chain but carries **no vote weight**. It is never inserted
into the validator set, so adding observers does not change quorum arithmetic.

Shape of the setup:

```toml
# on every validator
[[observers]]
validator_id = "observer-ph"
public_key = "<observer ed25519 public key, hex>"

[[peers]]
validator_id = "observer-ph"
address = "203.0.113.10:9000"
```

```toml
# on the observer
node_role = "observer"
validator_id = "observer-ph"
genesis_source = "/etc/citizen/genesis.json"   # same chain root as the validators

[[validators]]        # validators whose commit proofs it must verify
validator_id = "validator-eu"
public_key = "<validator key, hex>"

[[peers]]             # who to pull blocks from
validator_id = "validator-eu"
address = "198.51.100.10:9000"
```

How the read-only property is enforced:

- the observer identity is resolved from the receiver's own `[[observers]]` list
  (`AdmissionControl::check_handshake_role`), never from a claim in the message;
- an observer may only send `SyncRequest`. Proposals, prevotes, commits, governance messages
  and `NewEntry` writes from an observer are dropped with
  `dropping message a read-only observer may not send`;
- the observer runs no consensus engine and its API is write-disabled (`403
  write endpoints disabled for this node profile`);
- the observer signs its handshakes with its own persisted key, so validators can allowlist it
  by key. It generates that key on first boot and logs
  `observer identity (share this key with validators so they allowlist you)`.

Operational notes:

- observers must be listed in `[[peers]]` on the validators, otherwise validators never send
  them `Commit`, `Heartbeat` or `SyncResponse` (QUIC needs a reachable address, so a NAT'd
  observer needs a tunnel);
- the observer follows the chain from `Commit` broadcasts and pulls gaps with `SyncRequest`
  (200 blocks per batch, continuous polling);
- validator handshakes also require the observer to be reachable with the exact allowlisted
  key, so rotate that key deliberately.

## End-to-end test (3 validators, manifest enforced, one observer)

`scripts/e2e-multinode-sync.sh` boots a complete permissioned cluster on localhost and
asserts each property end to end:

1. a founding node mints genesis, which is exported and shared through `genesis_source`;
2. an admission manifest is signed by a trusted key and wired into every validator;
3. three validators finalize blocks with `quorum = 3 of 3`;
4. an observer, deliberately **outside** the manifest allowlist, syncs the chain;
5. killing one validator halts finality (the observer does not add vote weight);
6. restarting that validator restores finality and it catches up;
7. a manifest signed by an untrusted key is refused at startup.

```bash
cd citizen-protocol
cargo build -p citizen-node
./scripts/e2e-multinode-sync.sh            # full run, logs in /tmp/citizen-e2e
WITH_OBSERVER=0 ./scripts/e2e-multinode-sync.sh   # validators only
```

The trusted manifest signer is supplied at runtime with
`CITIZEN_MANIFEST_ACTIVE_KEYS=<hex>[,<hex>]` (also `..._TRANSITION_KEYS`, `..._REVOKED_KEYS`).
Without any configured key the manifest signature is only self-consistent, which is not an
authority gate; set at least one key for any permissioned deployment.

## Known-good behaviours the test locks in

- **Proposal retries are idempotent.** A leader that has not reached quorum re-broadcasts the
  exact pending proposal instead of rebuilding it. Rebuilding changes the header timestamp and
  entry root, which peers correctly classify as equivocation, and that used to freeze the chain
  permanently after a single failed round.
- **Stale QUIC connections are dropped.** A restarted peer leaves a zombie connection behind;
  QUIC keeps accepting writes into it until its idle timeout. Connections are now closed when a
  validator has been silent for 3 s (heartbeats normally arrive every 500 ms) or when it was in
  backoff and then reappeared, so sends dial fresh immediately.
- **Observers poll instead of depending on heartbeats**, and an empty sync response never
  triggers another request (that loop used to flood the network).

## Transport note (no shared CA)

With `quic_tls` unset, each node generates a self-signed certificate at startup, so certificate
pinning cannot work across hosts. In that mode the client accepts any peer certificate and peer
identity rests entirely on the admission handshake (Ed25519 signature over the handshake
payload, allowlist membership, network/genesis/manifest identity, clock skew, replay cache).
Configure `quic_tls` with a shared CA for production if you also want TLS-level mutual auth.

## Option A: automatic (recommended for "no internet" operation)

Add to `node.toml`:

```toml
offline_sync_enabled = true
offline_sync_bundle = "/var/lib/citizen/offline/bundle.json"
offline_sync_poll_interval_secs = 30   # 0 = import once at startup only
```

Behaviour:

- at startup, the bundle is imported **before** consensus and the API start, so the node
  boots already at the bundle tip;
- if `offline_sync_poll_interval_secs > 0`, the file is re-checked on that interval and any
  new blocks are applied live: drop a fresh bundle into place and the node catches up with
  no restart and no network;
- a missing file is not an error (the node simply waits for it);
- rejected bundles are logged and never partially applied, because a failing block aborts
  that import before it is stored.

## Option B: manual export / import

On a node that already has the history (any synced validator or observer):

```bash
# export heights 1..=5000 to a bundle
citizen-node export-blocks /etc/citizen/node.toml --from 1 --to 5000 --out /media/usb/bundle.json

# or only specify the tip
citizen-node export-blocks /etc/citizen/node.toml --to 5000 --out /media/usb/bundle.json
```

On the offline node:

```bash
citizen-node import-blocks /etc/citizen/node.toml --in /media/usb/bundle.json
```

Both commands print a JSON summary, for example:

```json
{ "from_height": 1, "to_height": 5000, "blocks": 5000, "local_height": 5000 }
```

The node must be stopped for `import-blocks` (RocksDB single-writer); the startup option
(A) is the safe path while the node is running.

## Incremental transfers

Bundles are additive and idempotent. Keep exporting forward windows:

```bash
citizen-node export-blocks node.toml --from 5001 --to 10000 --out /media/usb/bundle-5001-10000.json
```

Importing a window that overlaps the local tip is fine: blocks at or below the local
height are skipped, and the tip hash is re-checked.

## Same-genesis requirement

Both nodes must share the same genesis block. If `import-blocks` reports
`genesis mismatch`, the bundle belongs to a different chain (different
`manifest_digest`/network or a different `blockchain_mode` lineage). Do not try to
force it, re-export from the correct node.

## Seeding a global chain (genesis distribution)

A node that starts with an empty data directory mints its own genesis block, and that
block contains a random `entry_id` and timestamp. Two independently started nodes
therefore produce different chain roots and can never sync. Pick one founding node and
distribute its genesis to everyone else:

```bash
# 1. on the founding node, once
citizen-node export-genesis /etc/citizen/node.toml --out /etc/citizen/genesis.json

# 2. on every other node, with an empty data dir
cat >> /etc/citizen/node.toml <<'CONF'
genesis_source = "/etc/citizen/genesis.json"
CONF
systemctl restart citizen-node
```

Behaviour:

- empty data dir plus `genesis_source`: the exported block is installed instead of
  minting a new one, so all nodes share `genesis_hash`;
- existing data dir plus `genesis_source`: the file is verified against the local genesis
  and a mismatch aborts startup with
  `genesis_source rejected: ... does not match genesis_source` (no silent fork);
- `export-genesis` prints `network_id` and `genesis_hash`, which is what you compare
  across regions to confirm everyone is on one chain;
- the record carries a `content_hash` over the full block, so edits to the genesis entry
  (which the header hash alone would not catch) are rejected on load.

A freshly minted chain now logs a warning telling you to export its genesis, so a
multi-node deployment does not silently end up with one chain per machine.

## Peer backoff (unreachable peers do not stall broadcasts)

`QuicNetwork::broadcast` fans out to every configured peer. Each delivery is now bounded
by a 1.5 s timeout and tracked per peer:

- a failed or timed-out delivery records a failure and puts the peer in exponential
  backoff (2 s, 4 s, 8 s, 16 s, capped at 30 s);
- peers in backoff are skipped, so one dead region does not cost a timeout on every
  proposal, prevote, commit and heartbeat;
- the first successful delivery clears the backoff and logs `peer reachable again`;
- backoff state is available through `peer_health_snapshot()` (used by tests) and appears
  in logs as `peer unreachable, backing off`.

## Quorum sizing (any number of nodes)

Nothing in the consensus or sync path assumes a particular network size. `quorum_bps = 6667`
yields `quorum = N - floor((N-1)/3)`, which is the classic "tolerate `f` Byzantine validators"
threshold:

| Validators | Quorum | Tolerated failures |
|---|---|---|
| 1 | 1 | 0 (a single node chain commits on its own) |
| 2 | 2 | 0 (both must be online) |
| 3 | 3 | 0 |
| 4 | 3 | 1 |
| 5 | 4 | 1 |
| 6 | 5 | 1 |
| 7 | 5 | 2 |
| 30 | 21 | 9 |

So the same binary runs a one-node development chain, a three-node localnet, and a
thirty-node federation. Tune `quorum_bps` only if you deliberately want a weaker or stronger
rule: for example `5001` on two nodes allows either node to commit alone.

Partitions are safe (two sides can never both reach quorum) but the smaller side stops
producing blocks until it rejoins. Size validator groups per region so that any region you
expect to keep operating after a WAN split is at least quorum on its own, or accept that only
the majority side advances.

## Entry inclusion is persisted (no replay after restart)

Committed entries are recorded in the `included` column family, and proposers consult it in
addition to in-memory state. A restarted node no longer re-proposes history it already
committed (previously that produced duplicate inclusions in new blocks).

Chains created before this change have no inclusion index. On first startup the node builds
it once from the committed blocks and logs
`backfilled entry inclusion index entries=... latest_height=...`.

The set of replicated namespaces is derived from the namespaces defined in `node.toml`
(canonical namespaces are always included), so a deployment that defines its own namespaces
gets them gossiped and proposed without touching consensus code.

## Stale timestamps are rejected at ingress

An entry whose `timestamp` predates the chain genesis cannot be included in a block, so the
API now rejects it instead of queueing it forever:

```
entry timestamp ... precedes chain genesis ...; correct the client clock and resubmit
```

Check client clocks before blaming the network when a submission is refused.

## LAN fallback (no internet, but hosts can reach each other)

If the machines can talk on a LAN, no bundle is needed:

```toml
bind_addr = "0.0.0.0:9000"     # QUIC/UDP
[[peers]]
validator_id = "validator-alpha"
address = "192.168.1.10:9000"
```

Allow UDP 9000 between hosts. Peers are dialled by IP, so no DNS or internet access is
required. TLS (`quic_tls`) is optional.

## Limits

- Observers import bundles too, but their read-only API will only serve blocks that were
  imported (they never produce blocks).
- A bundle cannot carry off-chain encrypted file blobs; those live in the object store and
  must be copied separately if the deployment uses them.
- Bundle size scales with block count (JSON, pretty-printed). For very long chains export
  in windows.
