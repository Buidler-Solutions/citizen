# Post-quantum readiness in the Citizen protocol

This document describes the post-quantum work that is implemented in this workspace, the formats it introduces, and what remains. It is the committed counterpart to the design notes kept in local session logs.

## Status overview

| Area | Status | Where |
|---|---|---|
| Signature scheme registry (`ed25519`, `hybrid-ed25519-mldsa65`, `slhdsa-128s`) | Implemented | `crates/crypto` |
| Scheme-prefixed signatures accepted by ledger, api envelopes, wallet | Implemented | `crates/ledger`, `crates/api`, `crates/wallet` |
| Canonical JSON conformance across Rust, TypeScript SDK, browser and mobile wallet | Implemented | `docs/test-vectors/canonical_json_conformance.json` |
| Hybrid X25519 plus ML-KEM-768 DEK wrapping (Rust) | Implemented | `crates/pqwrap` (re-exported as `wallet::privacy`) |
| Hybrid DEK wrapping in TypeScript SDK and browser wallet, real XChaCha20-Poly1305 decrypt | Implemented | `sdk/typescript` (`/pqkem`), `wallet/browser` |
| Hybrid DEK wrapping in election admin and landing page backend | Implemented | `election-admin`, `landing-page/backend` |
| Hybrid Ed25519 plus ML-DSA-65 composite signatures (Rust and TypeScript) | Implemented | `crates/pqsign`, `sdk/typescript` (`/pqsign`), `wallet/browser` |
| Ledger hybrid submission verification and `require_signature_scheme` namespace rule | Implemented | `crates/ledger` |
| Governance vote signature verification | Implemented (Ed25519); hybrid votes need hybrid validator keys | `crates/governance` |
| Wallet ledger-verifiable signing (Ed25519 and hybrid) | Implemented | `crates/wallet` |
| Zero-import WASM wrap module for mobile | Implemented and verified | `crates/pq-wasm`, `docs/PQ_WASM_MODULE.md` |
| Mobile Dart host for the WASM module | Not implemented | needs a device-validated runtime |
| Consensus prevotes and commit proofs with composite keys | Implemented | `crates/consensus`, `crates/crypto` (`CommitProof.proof_scheme`) |
| `CommitProof.proof_scheme` and validator `signing_scheme` config | Implemented | `crates/types`, `crates/node` (`signing_scheme`, `mldsa_signing_key_hex`, `hybrid_public_key`) |
| TLS provider flip to `aws-lc-rs` (X25519MLKEM768) | Deferred | adds a C/CMake toolchain to cross-builds |
| SLH-DSA-128s checkpoint anchoring | Not implemented | late-phase item |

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
- Domains: `citizen.entry.v2` for ledger entries, `citizen.vote.v1` for governance votes, `citizen.prevote.v1` for consensus prevotes, `citizen.commit.v1` for commit proofs, `citizen.sig.v1` for the fixed test vector.
- Rust signs with the deterministic FIPS 204 ML-DSA variant; noble signs with the hedged variant. Verification accepts both.

## Vectors and verification

- `docs/test-vectors/pq/dek_wrap_hybrid.json`: one Rust-produced and one TypeScript-produced wrap. Every implementation unwraps every vector; Rust also re-derives the deterministic one.
- `docs/test-vectors/pq/sig_hybrid.json`: deterministic Rust signature vector, verified byte for byte by Rust, the SDK, and the browser wallet.
- `scripts/pq_wasm_smoke.mjs`: instantiates the built WASM module with no imports and checks the wrap vectors plus deterministic reproduction.
- `npm run interop:pqkem` and `npm run interop:pqsign` in `sdk/typescript` prove live Rust and TypeScript interop in both directions.
- CI: the `pqkem-interop` job runs the interop scripts, builds the WASM module, and runs its smoke.

## Key generation

- `cargo run -p citizen-validator-keygen -- --validator-id <id> --scheme hybrid-ed25519-mldsa65` emits the Ed25519 and ML-DSA-65 seeds, both public keys, the hybrid public key, and the hybrid DID. See `docs/NODE_OPERATOR_KEYGEN_RUNBOOK.md` section 4B.
- `citizen-wallet-cli generate-protocol-keypairs` emits reader X25519 and ML-KEM-768 key material, with the X25519 half now generated from independent entropy instead of being derived from the signing seed.
- `sdk/typescript` `pqkem` and `pqsign` subpaths expose `generateReaderKeyring` and `generateHybridKeyring` for Node and browser hosts.

## Security notes

- Composite signatures verify both components (AND semantics); removing or zeroing the ML-DSA half fails closed, as does a foreign label or an unreduced length.
- The WASM module takes all entropy from the host and has zero imports, so host entropy quality is the caller's responsibility.
- The hybrid wrap binds the wrap context (entry id or context id plus reader DID) and the ML-KEM ciphertext into the key derivation, so wraps for the same reader in different entries share no key.
- HNDL guidance: encrypt-then-commit flows should adopt hybrid wraps for new data; existing legacy wraps remain readable and can be re-wrapped on the next write.

Validator TOML can set `signing_scheme = "hybrid-ed25519-mldsa65"` plus `mldsa_signing_key_hex`. Peers publish `hybrid_public_key` on `ValidatorMetadata`. Hybrid prevotes are verified over `citizen.prevote.v1`. Because that domain is distinct from `citizen.commit.v1`, a hybrid prevote also carries `commit_signature` so the one-round protocol can assemble a verifying commit proof.

## Open gaps

- Hybrid governance votes can use `ValidatorMetadata.hybrid_public_key` once vote verification is switched onto that field.
- Hybrid multisig co-signatures in the API envelope path verify Ed25519 only; single-signer envelopes already reach hybrid ledger verification.
- The mobile wallet needs a Dart WASM host; `docs/PQ_WASM_MODULE.md` lists the options.
- TLS hybrid key exchange waits on the `aws-lc-rs` provider flip.
