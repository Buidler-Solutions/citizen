# Post-quantum readiness in the Citizen protocol

This document describes the post-quantum work that is implemented in this workspace, the formats it introduces, and what remains. It is the committed counterpart to the design notes kept in local session logs.

## Highlights: what the initiative delivers

Post-quantum cryptography is active in this workspace today, in hybrid combination with the classical primitives rather than instead of them. Hybrid means AND semantics: an attacker must break both halves to succeed, and verification fails closed if the post-quantum component is stripped, relabeled, or truncated.

- **Confidentiality of recorded data.** Every encrypting surface (Rust, TypeScript SDK, browser reader, mobile wallet, election admin, landing relay) wraps payload DEKs with `x25519-mlkem768-hkdfsha256-xchacha20poly1305`. Data written today is protected against harvest-now-decrypt-later: a future quantum adversary cannot retroactively decrypt it. Legacy wraps remain readable and are re-wrapped on the next write.
- **Root of trust.** Consensus prevotes and commit proofs are hybrid ML-DSA-65, checkpoint anchors are SLH-DSA-128s, QUIC negotiates X25519MLKEM768, and admission handshakes reject downgrades back to Ed25519. A validator set runs uniformly hybrid; the node refuses to start on a mixed configuration.
- **Committed history is sealed.** Finality rests on the block hash, hybrid validator signatures, and anchor witnesses, so an entry signed classically is still committed irreversibly.
- **Verified end to end, including real devices.** Cross-language vectors, bidirectional Rust and TypeScript interop, nightly libFuzzer soaks, CI interop jobs, and a full on-device mobile loop: a phone wallet signs a submission, the finalized entry carries a hybrid wrap addressed to the wallet's own reader, and the phone decrypts it with its auto-derived reader key material.

What this is not: the implementations are not FIPS 140-3 or CAVP-validated modules, and the external audit gate of `docs/PQ_ENFORCEMENT_READINESS.md` is still open. Hybrid-only enforcement applies only to namespaces that have flipped through the gated rollout, and browser and mobile account signing is still Ed25519 while the writer migration completes. The accurate claim is implemented and device-verified, not certified.

## Status overview

| Area | Status | Where |
|---|---|---|
| Signature scheme registry (`ed25519`, `hybrid-ed25519-mldsa65`, `slhdsa-128s`) | Implemented | `crates/crypto` |
| Scheme-prefixed signatures accepted by ledger, api envelopes, wallet | Implemented | `crates/ledger`, `crates/api`, `crates/wallet` |
| Canonical JSON conformance across Rust, TypeScript SDK, browser and mobile wallet | Implemented | `docs/test-vectors/canonical_json_conformance.json` |
| Hybrid X25519 plus ML-KEM-768 DEK wrapping (Rust) | Implemented | `crates/pqwrap` (re-exported as `wallet::privacy`) |
| Hybrid DEK wrapping in TypeScript SDK and browser wallet, real XChaCha20-Poly1305 decrypt | Implemented | `sdk/typescript` (`/pqkem`), `wallet/browser` |
| Hybrid DEK wrapping in election admin and landing page backend | Implemented | `election-admin`, `landing-page/backend` |
| Hybrid relay signing for onboarding runtime envelopes | Implemented | `landing-page/backend` (`src/lead/pqsign.ts`, reproduces the Rust signature vector byte for byte) |
| Hybrid Ed25519 plus ML-DSA-65 composite signatures (Rust and TypeScript) | Implemented | `crates/pqsign`, `sdk/typescript` (`/pqsign`), `wallet/browser` |
| Ledger hybrid submission verification and `require_signature_scheme` namespace rule | Implemented | `crates/ledger` |
| Governance vote signature verification | Implemented (Ed25519 and hybrid) | `crates/governance` |
| Wallet ledger-verifiable signing (Ed25519 and hybrid) | Implemented | `crates/wallet` |
| Zero-import WASM wrap module for mobile | Implemented and verified | `crates/pq-wasm`, `docs/PQ_WASM_MODULE.md` |
| Mobile Dart host for the WASM module | Implemented and validated on Android and iOS devices; full on-device submission and decrypt loop verified on Android | `wallet/mobile` (`pq_wrap_service.dart`) |
| Consensus prevotes and commit proofs with composite keys | Implemented | `crates/consensus`, `crates/crypto` (`CommitProof.proof_scheme`) |
| `CommitProof.proof_scheme` and validator `signing_scheme` config | Implemented | `crates/types`, `crates/node` (`signing_scheme`, `mldsa_signing_key_hex`, `hybrid_public_key`) |
| Admission manifest hybrid signatures in the dual-key transition window | Implemented | `crates/node` (`admission/manifest.rs`), `tools/validator-keygen` (`sign-manifest`) |
| QUIC TLS with X25519MLKEM768 | Implemented (default) | `crates/network` (`pq-tls` feature, `aws-lc-rs` provider) |
| Simulation harness signing-scheme injection and commit-proof weight baseline | Implemented | `crates/simulation`, `crates/types` (`SimulationConfig.signing_scheme`) |
| SLH-DSA-128s primitives (keygen, sign, verify over `citizen.checkpoint.v1`) | Implemented | `crates/pqsign`, `tools/validator-keygen` |
| SLH-DSA-128s checkpoint anchor verification (`checkpoint_anchor_policy`) | Implemented | `crates/ledger` |
| Periodic anchor emission by the node (`checkpoint_anchor` config block) | Implemented | `crates/node` |
| Wallet login relay with hybrid challenge scheme (`citizen_hybrid_ed25519_mldsa65`) and enrolment policy `AUTH_REQUIRE_HYBRID` | Implemented | `wallet/backend` (`src/server.js`, `test/hybrid-login.test.js`) |
| Mobile wallet hybrid login key and ML-DSA-65 signing over the zero-import WASM module | Implemented and validated on device | `wallet/mobile` (`pq_wrap_service.dart`, `crypto_service.dart`), `crates/pq-wasm` (`pq_hybrid_public_key`, `pq_hybrid_sign`) |
| Browser extension hybrid login key, published with `ctzn_getCitizenSigner` and used by `ctzn_signAuthChallenge` | Implemented | `wallet/browser` (`src/loginIdentity.ts`, `src/background.ts`) |
| Onboarding site hybrid negotiation with explicit classical fallback reasons | Implemented | `landing-page/frontend` (`components/WalletOnboardingLogin.tsx`) |
| Hybrid contract signatures for admin actions (`host_verify_signature_with_key`, key commitment per admin record, key presented per action) | Implemented and verified on a running node | `crates/execution`, `crates/ledger`, `crates/contract-sdk`, `modules/admin-registry-v2` |
| Admin console signs admin actions with the hybrid scheme over `citizen.contract.v1` | Implemented | `election-admin` (`src/App.tsx`) |

## Login (wallet connect) migration

Login signatures are the one surface already migrated end to end, because an
impersonated wallet is the cheapest attack against a public identity. The relay
accepts a `citizen_hybrid_ed25519_mldsa65` challenge, verifies both halves over
`citizen.login.v1`, and refuses a classical signature once that address has
enrolled a hybrid key (`AUTH_REQUIRE_HYBRID=enrolled`, `always` for the global
cutover). The account address stays derived from the Ed25519 half so identities
do not migrate; resistance comes from the verification policy.

Client side, the mobile wallet derives an ML-DSA-65 seed with HKDF-SHA256
(`citizen.wallet.login.mldsa.v1`) and signs inside the WASM module, the browser
extension derives the same seed with noble hashes, and both publish the hybrid
public key during pairing so dApps can request the hybrid scheme. Failures are
reported explicitly (`loginPublicKeyUnavailable`, unreachable relay) rather than
silently downgrading to classical.

Operator documentation: `docs/wallets/post-quantum-login.md`.

## Civic election ballots

Election ballots are confidentiality surface number two after the DEK wrap.
A ballot recorded today under a purely classical key exchange could be
decrypted later once a CRQC exists, which is exactly the harvest-now-decrypt-
later threat the wrap construction addresses, so ballots now use the same
hybrid KEM.

- The election admin console generates a tally keyring (independent X25519
  secret plus 64-byte ML-KEM-768 seed) when it opens the election. The
  private half stays in the admin's browser; the public half is published in
  the `OPEN_ELECTION` payload as `tally_x25519_public_key` and
  `tally_mlkem_public_key`, with `tally_kem_algorithm` and `tally_reader_id`
  pinned alongside.
- The civic-voting dApp wraps a random 32-byte DEK with the hybrid
  construction for the tally keyring, encrypts the selections with
  XChaCha20-Poly1305 under that DEK, and casts a ballot carrying
  `enc_ballot`, `epk`, `wrapped_dek`, `wrap_context`, `reader_id`,
  `wrap_version`, and `kem_algorithm`. The wrap context is
  `<election_id>:<reader_id>`, so a wrap cannot be replayed against a
  different election.
- `election_ballot_policy` validates the wrap metadata it can see without
  decrypting (field presence, hex encodings, the 1161-byte wrap wire length,
  `wrap_version = 2`, and the pinned KEM algorithm) and keeps enforcing one
  ballot per wallet and per verified person. Candidate validity is enforced
  at tally time by the console that holds the keyring, since the selections
  are sealed.
- Legacy elections opened with the classical P-256 `tally_public_key` are
  rejected by the dApp with an explicit error instead of silently downgrading
  to a classical wrap or a plaintext ballot.

The tally keyring is browser-local key material: losing it loses the
election's tally, so operators back it up alongside the election id.

## Migration order and rationale

The migration follows the threat timeline rather than a big-bang switch. Confidentiality breaks retroactively, long-lived trust anchors must survive past CRQC arrival, and ordinary author signatures are only forgeable once a cryptographically relevant quantum computer actually exists. Each class therefore migrates on a different schedule, and enforcement flips only after every writer can sign hybrid.

### Confidentiality is retroactively attackable

Data recorded today under purely classical key exchange can be decrypted later once a CRQC exists (harvest now, decrypt later). Recorded ciphertext cannot be repaired after the fact, only re-encrypted on the next write. This is why hybrid X25519 plus ML-KEM-768 DEK wrapping shipped first across every encrypting surface (Rust, TypeScript SDK, browser reader, mobile, election admin, landing relay), and why the security notes below steer new encrypt-then-commit flows to hybrid wraps.

### The root of trust migrates first and must be uniform

Consensus prevotes, commit proofs, and admission handshakes are hybrid now, checkpoint anchors are signed with stateless hash-based SLH-DSA-128s, and QUIC negotiates X25519MLKEM768. These artifacts are what every dApp and user ultimately anchors trust to, so they carry the strongest requirement: a validator set must be uniformly hybrid (mixed commit proofs cannot finalize, and the node refuses to start on a mixed configuration). A network migrates its validators in one coordinated rollout.

### Committed history is sealed even when an entry signs classically

An entry included in a block is committed by that block's hash, the hybrid validator signatures on the block chain, and the anchor witnesses. A future quantum adversary therefore cannot rewrite or reorganize what was already finalized, even when the entry itself carries a classical Ed25519 signature: the classical entry signature does not weaken the finality of the block that committed it. What a CRQC can still do with a classical writer key is forge new messages under that key after arrival (forward impersonation). That residual risk is bounded, is only realized once a CRQC exists, and is retired by migrating writers before their namespaces flip.

### Why Ed25519 writers are still accepted

Enforcement is per namespace, opt-in through governance, and gated on readiness evidence (`config/pq/enforcement-status.json`). The ledger deliberately keeps accepting classical entries during the transition so writer surfaces can migrate one at a time without coordination. Validators are held to the stricter uniformity rule because they are the trust anchor; ordinary writers are not.

### Migration stages

1. Root of trust: hybrid validator signing, hybrid handshakes, SLH-DSA anchors, PQ TLS. Done and running on the hybrid triolet localnet, including live finalization of hybrid-signed entries.
2. Data plane: hybrid KEM wrap for encrypted payloads on every encrypting surface. Done.
3. Writer surfaces opt in: the Rust wallet and the landing page relay sign hybrid now; the TypeScript SDK and browser wallet ship vector-verified hybrid primitives; browser and mobile wallet account signing remains Ed25519 only and is the designated next step.
4. Enforcement flip: namespaces adopt `require_signature_scheme` one by one under the gates and staged flip in `docs/PQ_ENFORCEMENT_READINESS.md`, with a rehearsed rollback path.

## Formats

### Hybrid DEK wrap (`x25519-mlkem768-hkdfsha256-xchacha20poly1305`)

- Wire: `version(1B = 2) || nonce(24B) || mlkem768_ciphertext(1088B) || xchacha20poly1305_ciphertext_plus_tag`, hex encoded. A 32-byte DEK yields 1161 bytes.
- Key: `HKDF-SHA256(ikm = x25519_shared || mlkem_shared || mlkem_ciphertext, salt = none, info = "citizen.pq.wrap.v1" || 0x00 || wrap_context || 0x00 || reader_did)`.
- Reader key material: independent X25519 secret plus a 64-byte ML-KEM-768 seed, exported as `reader_x25519_*` and `reader_mlkem_*` hex fields by `generate-protocol-keypairs`.
- Legacy `x25519-xchacha20poly1305` wraps (24-byte nonce) and older `x25519-chacha20poly1305` wraps keep working on every surface.

### Hybrid signature (`hybrid-ed25519-mldsa65`)

- Preimage: `domain || 0x00 || "hybrid-ed25519-mldsa65" || 0x00 || message`. The scheme label is bound into what is signed, so a stripped PQ component cannot verify.
- Wire: `hybrid-ed25519-mldsa65:<hex(ed25519_signature(64) || mldsa65_signature(3309))>`.
- Public key: `ed25519(32) || mldsa65(1952)` bytes, used as `did:key:hybrid-ed25519-mldsa65:<hex>`.
- Domains: `citizen.entry.v2` for ledger entries, `citizen.vote.v1` for governance votes, `citizen.prevote.v1` for consensus prevotes, `citizen.commit.v1` for commit proofs, `citizen.manifest.v1` for admission manifests, `citizen.handshake.v1` for admission handshakes, `citizen.checkpoint.v1` for SLH-DSA checkpoint anchors, `citizen.sig.v1` for the fixed test vector.
- Rust signs with the deterministic FIPS 204 ML-DSA variant; noble signs with the hedged variant. Verification accepts both.


### Checkpoint anchor (`SLH-DSA-128s`)

A `checkpoint.anchor` namespace can require `checkpoint_anchor_policy`, which validates an entry that commits to a height and block hash under an independent hash-based signature:

```json
{
  "height": 128,
  "block_hash": "<hash_block_header of the stored block>",
  "anchor_public_key": "<32-byte hex>",
  "anchor_signature": "slhdsa-128s:<hex>"
}
```

The rule fails closed unless: `config.allowed_anchor_keys` lists the public key, the height exists on the stored chain, `block_hash` matches the stored block's header hash, the SLH-DSA signature verifies over `checkpoint_anchor_message(height, block_hash)` in `citizen.checkpoint.v1`, and the height is strictly greater than the previous anchor in the namespace. Anchors are witnesses only: they never rewrite history.


A node can emit anchors itself:

```toml
[checkpoint_anchor]
namespace = "checkpoint.anchor"
signing_key_hex = "<48-byte SLH-DSA-128s seed from `--scheme slhdsa-128s`>"
interval_blocks = 100
```

The emitter polls the chain tip, and when the tip has advanced at least `interval_blocks` past the last anchor in the namespace it builds an `ANCHOR_CHECKPOINT` entry, signs the anchor payload with SLH-DSA, signs the entry itself with the validator key (so `require_signature` also works), and submits it through the normal ledger and gossip path. Bad seeds and a zero interval fail at startup rather than at the first interval.

The triolet localnet configs bootstrap `checkpoint.anchor` on all three validators with a shared dev anchor key, and only `validator-alpha` emits, every 20 blocks, so the path runs outside unit tests.

## Vectors and verification

- `docs/test-vectors/pq/dek_wrap_hybrid.json`: one Rust-produced and one TypeScript-produced wrap. Every implementation unwraps every vector; Rust also re-derives the deterministic one.
- `docs/test-vectors/pq/sig_hybrid.json`: deterministic Rust signature vector, verified byte for byte by Rust, the SDK, and the browser wallet.
- `scripts/pq_wasm_smoke.mjs`: instantiates the built WASM module with no imports and checks the wrap vectors plus deterministic reproduction.
- `npm run interop:pqkem` and `npm run interop:pqsign` in `sdk/typescript` prove live Rust and TypeScript interop in both directions.
- On-device mobile loop (2026-12-09, Android): a phone wallet paired through Citizen Link, signed an onboarding payload, the relay wrapped the DEK hybrid for the wallet reader, and the entry finalized with two wraps (the configured reader and the wallet reader). The phone then fetched the entry by id through the explorer backend and decrypted the plaintext with its own reader key material: the X25519 secret derived from the mnemonic, and the ML-KEM seed derived from it via HKDF. The loop closed a real gap: the mobile WASM host previously exported the reader ML-KEM public key into a 512-byte buffer and returned a buffer-too-small error that surfaced as a null key, so relays wrapped entries without a wallet-readable copy. The export now allocates and validates the exact 2368-character key length, and `test/pq_wrap_service_test.dart` derives the reader ML-KEM public key from the vector as a regression test.
- `fuzz/` holds libFuzzer targets for the highest-risk parsers: `signature_scheme` (scheme label plus signature parsing), `commit_proof_segments` (scheme dispatch over arbitrary proof strings), and `hybrid_wrap` (hybrid DEK unwrap wire format). Run them with `cargo install cargo-fuzz` followed by `cargo fuzz run signature_scheme` from `citizen-protocol`. A 60-second soak ran 4.06M, 2.21M, and 2.98M executions, and a follow-up 300-second soak per target ran 18.7M, 13.7M, and 3.4M executions, with no crashes in either round; `PQ Fuzz` repeats this nightly, and `docs/PQ_ENFORCEMENT_READINESS.md` tracks the required seven consecutive green nights.
- CI: the `pqkem-interop` job runs the interop scripts, builds the WASM module, and runs its smoke.

## Key generation

- `cargo run -p citizen-validator-keygen -- --validator-id <id> --scheme hybrid-ed25519-mldsa65` emits the Ed25519 and ML-DSA-65 seeds, both public keys, the hybrid public key, and the hybrid DID. See `docs/NODE_OPERATOR_KEYGEN_RUNBOOK.md` section 4B.
- `citizen-wallet-cli generate-protocol-keypairs` emits reader X25519 and ML-KEM-768 key material, with the X25519 half now generated from independent entropy instead of being derived from the signing seed.
- `sdk/typescript` `pqkem` and `pqsign` subpaths expose `generateReaderKeyring` and `generateHybridKeyring` for Node and browser hosts.
- `cargo run -p citizen-validator-keygen -- --validator-id <anchor> --scheme slhdsa-128s` emits the 48-byte SLH-DSA-128s seed (`slhdsa_signing_key_hex`) and its 32-byte public key. Checkpoint anchors sign `checkpoint_anchor_message(height, block_hash)` under `citizen.checkpoint.v1`; signatures are 7,856 bytes and verification is deterministic.
- `cargo run -p citizen-validator-keygen -- sign-manifest --payload <payload.json> [--scheme hybrid-ed25519-mldsa65] --signing-key-hex <seed> [--mldsa-signing-key-hex <seed>]` prints one manifest signature object, so a manifest can carry an Ed25519 and a hybrid signature in the same dual-signature window. See `docs/NETWORK_IDENTITY_CHANGE_RUNBOOK.md`.

## Security notes

- Composite signatures verify both components (AND semantics); removing or zeroing the ML-DSA half fails closed, as does a foreign label or an unreduced length.
- The WASM module takes all entropy from the host and has zero imports, so host entropy quality is the caller's responsibility.
- The hybrid wrap binds the wrap context (entry id or context id plus reader DID) and the ML-KEM ciphertext into the key derivation, so wraps for the same reader in different entries share no key.
- HNDL guidance: encrypt-then-commit flows should adopt hybrid wraps for new data; existing legacy wraps remain readable and can be re-wrapped on the next write.
- Enforcement is per namespace through `require_signature_scheme`; `docs/POST_QUANTUM_ENFORCEMENT_RUNBOOK.md` covers the rule shape, rollout, verification steps, and rollback.

Validator TOML can set `signing_scheme = "hybrid-ed25519-mldsa65"` plus `mldsa_signing_key_hex`. Commit proofs are aggregated per scheme, so a validator set must be uniformly hybrid or uniformly Ed25519: the node refuses to start when its own scheme and a configured validator's `hybrid_public_key` disagree, instead of stalling at the first block. Migrating a network means switching every validator in one coordinated rollout. Peers publish `hybrid_public_key` on `ValidatorMetadata`. Hybrid prevotes are verified over `citizen.prevote.v1`. Because that domain is distinct from `citizen.commit.v1`, a hybrid prevote also carries `commit_signature` so the one-round protocol can assemble a verifying commit proof.

### Transport (X25519MLKEM768 plus ML-DSA-65 certificates)

`citizen-network` builds with the `pq-tls` feature by default, which compiles
rustls with the `aws-lc-rs` provider and `prefer-post-quantum`. QUIC then
negotiates `X25519MLKEM768` ahead of the classical groups.
`cargo build --no-default-features` keeps the *ring* provider for builds where
the C toolchain is unavailable; `citizen_network::PQ_TLS_ENABLED` reports which
provider a binary carries, and a unit test asserts the key-exchange list
matches the feature. Release builds cross-compile `aws-lc-sys` for
`aarch64-unknown-linux-gnu`, so `protocol-release.yml` passes the aarch64
`CC`/`CXX`/`AR` and the workflow installs `libclang-dev` for bindgen.

Certificate authentication is ML-DSA-65 as well. `citizen-pq-certgen`
(`tools/pq-certgen`) generates the localnet CA and validator leaf
certificates, and `scripts/generate_localnet_quic_certs.sh` calls it, so
`run_solo.sh`, `run_triolet.sh`, and `run_localnet.sh --fresh` all produce an
ML-DSA-65 chain. rustls signs the TLS 1.3 CertificateVerify with the ML-DSA
key and the vendored webpki verifies the ML-DSA chain, so both halves of the
handshake are post-quantum: the key exchange and the certificate signatures.
`cargo test -p citizen-pq-certgen` runs a real QUIC handshake over an ML-DSA-65
chain to keep that property covered.

The same provider and the same ML-DSA-65 chain also serve TLS over TCP, which
runs on the same port as QUIC. Peers dial QUIC first and fall back to TCP when
a network filters UDP (`transport = "auto"`), or can be pinned to either
transport in the node config, so offline LAN clusters sync without internet
access on either protocol.

One implementation note matters for reviewers: quinn's convenience
constructors (`with_single_cert`, `with_root_certificates`) select their
provider through an internal feature check that prefers *ring* whenever the
ring feature is compiled in, and every build here compiles ring. `PeerNetwork`
therefore builds the rustls server and client configs with
`builder_with_provider(default_crypto_provider())` and wraps them in
`QuicServerConfig`/`QuicClientConfig`. Without that, a `pq-tls` build would
boot with the classical provider and silently skip X25519MLKEM768 and
ML-DSA certificates.

### Peer handshake identity

A validator configured with `signing_scheme = "hybrid-ed25519-mldsa65"` signs its admission handshake twice: the usual Ed25519 signature, plus a composite signature over `citizen.handshake.v1`. The handshake carries `hybrid_public_key` and `hybrid_handshake_signature`, both omitted when a peer is Ed25519 only.

- The hybrid public key is part of the signed payload, so it cannot be swapped in transit.
- The hybrid key must belong to the same identity as the Ed25519 key: the Ed25519 half of the published hybrid key has to equal `public_key`, otherwise the handshake is rejected.
- A reviewer that has published a hybrid key for a validator (`ValidatorMetadata.hybrid_public_key`) rejects a handshake that omits it, with the `hybrid_key_mismatch` rejection reason, so the peer identity cannot be downgraded back to Ed25519.
- Ed25519-only handshakes keep their exact preimage (the hybrid fields use a separate payload variant), so mixed networks stay compatible while peers migrate.

## Simulation baseline

`SimulationConfig.signing_scheme` selects `ed25519` (default) or `hybrid-ed25519-mldsa65`; `cargo run -p citizen-simulation --bin run -- --scheme <label>` and the release matrix report both carry the scheme. The harness seeds a genesis block per node, so scenarios actually finalize blocks (before this, no node had height 0 and every height-1 proposal failed validation).

Reported `commit_proof_weight` is measured from a real signature of each scheme:

| Scheme | Segment per validator | 50 validators | 100 validators |
|---|---|---|---|
| `ed25519` | 142 B | 7,149 B | 14,299 B |
| `hybrid-ed25519-mldsa65` | 6,783 B | 339,199 B | 678,399 B |

Signing cost measured by the `hybrid_signing_is_slower_and_reports_baseline` test (median of 25 signatures): Ed25519 13 us versus hybrid 749 us in release, and 93 us versus 15,664 us in the debug profile. The ML-DSA half dominates and is the number the D1 parameter-set gate reads: ML-DSA-44 signatures (2,420 B) would cut the per-validator segment to about 4.4 KB and a 100-validator commit proof to about 440 KB if the 663 KB ML-DSA-65 figure proves too large for block and sync budgets.

Release matrix (27 runs per scheme, 10 s each, debug profile): the `normal` scenario finalized 5 blocks with ed25519 and 2 blocks with hybrid at 50 validators, and 0 blocks under either scheme at 100 validators, where a round needs 67 prevotes and the mock network plus 1 s block time is already the limit. Network latency percentiles are identical across schemes (p50 about 110 ms, p99 about 193 ms) because the mock model dominates; the finalization difference is hybrid signature verification cost inside message handling, which a release build reduces by roughly an order of magnitude. The 100-validator stall predates this work and is a harness timing limit, not a signing-scheme effect.

## Open gaps

- Transaction and dApp signing surfaces are still Ed25519 only: account creation, `ctzn_signCitizenTx`, and direct submit derive SLIP-0010 Ed25519 keys, and the extension's `pqsign` module is vector-verified but not wired into entry signing. That remains the writer migration step before ledger enforcement can flip; the relay's login policy is independent of it and already enforced.
- The admission manifest `validator_allowlist` carries Ed25519 keys only, so a validator's hybrid key reaches peers through config (`hybrid_public_key`) rather than through the manifest itself.
- Anchors depend on the anchor namespace being bootstrapped with `checkpoint_anchor_policy`; the node only emits when its `checkpoint_anchor` block is configured.
