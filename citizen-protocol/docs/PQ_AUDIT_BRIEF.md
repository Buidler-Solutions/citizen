# Post-quantum audit brief

This is the scope, contract, and evidence pack for an external review of the Citizen post-quantum implementation. It exists so an auditor can start from the formats and invariants instead of reverse-engineering them, and so the enforcement gate in `docs/POST_QUANTUM.md` has a defined exit condition.

Status: **not yet audited**. Post-quantum paths stay opt-in per namespace and per validator until this review closes.

## In scope

| Component | Path | Why |
|---|---|---|
| Composite signatures | `crates/pqsign` | Ed25519 + ML-DSA-65 AND-composite, seed handling, domain binding, commit-proof and checkpoint helpers |
| Hybrid key wrapping | `crates/pqwrap` | X25519 + ML-KEM-768 combiner, XChaCha20-Poly1305 sealing, wire format |
| Zero-import WASM build | `crates/pq-wasm` | Mobile-facing build of the wrap path; must take all entropy from the host |
| Scheme dispatch | `crates/crypto` | `SignatureScheme` label parsing, commit-proof verification, canonical JSON |
| Policy and verification wiring | `crates/ledger`, `crates/api`, `crates/consensus`, `crates/governance`, `crates/network` | Where the primitives are actually enforced |
| TypeScript mirrors | `sdk/typescript` (`pqsign`, `pqkem`), `wallet/browser` | Cross-implementation parity with the Rust primitives |

## Out of scope

- TLS key exchange via `aws-lc-rs` (already FIPS-validated upstream); review only the provider selection in `crates/network`.
- SHA-256, BLAKE3, Ed25519, X25519, and XChaCha20-Poly1305 internals.
- The internals of the PQ crates beyond confirming the API is used as documented; the audit question is whether our usage is correct and whether the crates' published guarantees hold for our parameters.

## Dependencies under review

| Crate | Version | Notes |
|---|---|---|
| `ml-dsa` | 0.1.2 | RustCrypto, pure Rust, FIPS 204 |
| `ml-kem` | 0.3.4 | RustCrypto, pure Rust, FIPS 203 |
| `slh-dsa` | 0.2.0 | RustCrypto, pure Rust, FIPS 205; upstream says it has never been independently audited |
| `ed25519-dalek` | 2.x | Classical half of the composite |
| `aws-lc-rs` | 1.19.0 | TLS provider only |
| `@noble/post-quantum` | 0.7.1 | TypeScript half of every parity test |

None of the three PQ crates carries a published independent audit at these versions. That is the reason this review exists.

## Parameters

| Purpose | Choice | Sizes |
|---|---|---|
| Signatures (entries, votes, prevotes, manifests, handshakes) | Ed25519 + ML-DSA-65, both required | public key 32 + 1952 B, signature 64 + 3309 B |
| DEK wrapping | X25519 + ML-KEM-768, HKDF-SHA256, XChaCha20-Poly1305 | ciphertext 1088 B, nonce 24 B, wrap 1161 B for a 32-byte DEK |
| Checkpoint anchors | SLH-DSA-SHA2-128s | public key 32 B, signature 7856 B |

## Cryptographic contract to break

Every item below is an explicit test the auditor should attempt:

1. **AND semantics.** Removing, zeroing, truncating, or replacing either half of a composite signature must fail. Same for a wrap whose ML-KEM ciphertext is altered.
2. **Label binding.** The scheme label is inside the preimage (`domain || 0x00 || label || 0x00 || message`). Relabelling a signature, or verifying it under another domain, must fail.
3. **Identity binding.** A hybrid public key whose Ed25519 half does not equal the advertised `public_key` must be rejected in handshakes, validator metadata, and commit proofs.
4. **Downgrade.** A bare-hex or `ed25519:` signature must never satisfy a namespace that requires `hybrid-ed25519-mldsa65`, and an Ed25519-only handshake must not satisfy a peer that published a hybrid key.
5. **Canonicalisation.** Signatures verify only over the canonical JSON defined in `crates/crypto`; key ordering differences between surfaces must not produce collisions or acceptances.
6. **KDF transcript.** The wrap key derivation mixes both shared secrets and the ML-KEM ciphertext with the wrap context and reader DID; a wrap must not decrypt under a different context, reader, or entry.
7. **Determinism and reuse.** Rust signs ML-DSA deterministically and SLH-DSA deterministically; TypeScript signs hedged. Both must verify, and nonce reuse must not be possible in the wrap path.
8. **Entropy.** The WASM module has zero imports; it must fail rather than degrade when the host supplies weak entropy.
9. **Parser hardening.** Arbitrary scheme strings, commit-proof segments, and wrap bytes must not panic, and must fail closed.
10. **Key material handling.** Seeds are zeroizing, never logged, and never serialized outside the operator key tooling.

## Evidence pack

- Formats and domains: `docs/POST_QUANTUM.md`.
- Vectors: `docs/test-vectors/pq/dek_wrap_hybrid.json`, `docs/test-vectors/pq/sig_hybrid.json`, `docs/test-vectors/canonical_json_conformance.json`.
- Cross-implementation proofs: `npm run interop:pqkem`, `npm run interop:pqsign`, `scripts/pq_wasm_smoke.mjs`.
- Fuzz targets and seeds: `fuzz/fuzz_targets/*`, `fuzz/seeds/*`; the `PQ Fuzz` workflow runs them nightly.
- Enforcement tests: `citizen-ledger` (`require_signature_scheme`, `downgrade_attempts_against_hybrid_namespace_are_rejected`), `citizen-node` (manifest, handshake, anchor tests), `citizen-governance` (hybrid vote tests).
- Behavioural baseline: simulation matrix results in `docs/POST_QUANTUM.md`.

## Expected deliverables

1. Findings with severity, reproduction, and affected file:line.
2. An explicit statement per crate version on whether the published guarantees hold for our parameters and usage.
3. A judgement on the combiner transcript and the domain-separated preimages.
4. Residual-risk statement suitable for publishing next to the enforcement flip.

## Engagement pack

**Shortlist** (PQ or crypto-adjacent review experience): Trail of Bits, Zellic, Least Authority, NCC Group, Kudelski Security. Ask each for a fixed-scope proposal against this brief rather than an open-ended retainer.

**Statement of work outline**

1. Desk review of this brief plus `docs/POST_QUANTUM.md` (1-2 days).
2. Manual review of `crates/pqsign`, `crates/pqwrap`, `crates/pq-wasm`, and the scheme dispatch in `crates/crypto` (core).
3. Attack execution against the nine contract items, reproducing each in the test suite or fuzz targets.
4. Review of the TypeScript mirrors in `sdk/typescript` and `wallet/browser` for parity drift.
5. Report with findings, per-crate guarantee statement, and residual-risk paragraph.

**Access and logistics**: source at the `post-quantum` branch, no production credentials required. The reviewer needs only `cargo test --workspace`, `npm run interop:pqkem`, `npm run interop:pqsign`, and `cargo +nightly fuzz run <target>`; all of them run offline once dependencies are fetched. Expect roughly one to two weeks of reviewer time for the scope above.

**What we deliver with the brief**

- This document and the status page.
- Pinned dependency list from `Cargo.lock` and `sdk/typescript/package.json`.
- Test vectors, interop scripts, fuzz seeds, and the readiness gate that keeps enforcement off until the review closes.

## Interim controls until the review closes

- Namespace enforcement stays opt-in through `require_signature_scheme`; no production namespace requires hybrid today.
- Versions are pinned; changes to any crate above require a note in `docs/POST_QUANTUM.md`.
- The fuzz lane, parity scripts, and downgrade tests are the standing regression gate.
- Enforcement flips only after findings are closed and the residual-risk statement lands in `docs/POST_QUANTUM.md`.
