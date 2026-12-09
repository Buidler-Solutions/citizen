# Post-quantum enforcement readiness

Flipping a namespace to hybrid-only is a governance action, and it is gated on four pieces of evidence. This document defines each gate, where its evidence lives, and the staged rollout that follows. The machine-checkable status is `config/pq/enforcement-status.json`; a node test fails if any config enforces a post-quantum scheme while that file still reports `pending`.

## Why the flip is staged and gated

The ledger keeps accepting classical Ed25519 writer signatures until enforcement flips because the risk profile allows it. A classical signature is only forgeable once a CRQC exists, and committed history is already sealed by hybrid validator signatures and SLH-DSA anchors, so an entry's classical signature does not weaken the finality of the block that committed it. The residual risk of a classical writer key is forward impersonation after CRQC arrival, and it is retired by migrating every writer before its namespace flips, not by rushing the flip itself.

The gates below exist so the flip happens only once every writer can emit hybrid entries, the primitives have survived a fuzz soak and external audit, and the rollback path has been rehearsed. `docs/POST_QUANTUM.md` documents the full migration order and the reasoning behind it.

## Gates

### A. Audit closed

- External review scoped by `docs/PQ_AUDIT_BRIEF.md` is complete.
- Every finding is closed or explicitly accepted with a rationale.
- Residual-risk statement published in `docs/POST_QUANTUM.md`.
- Evidence field in the status file points at the report.

### B. Fuzz soak

- The `PQ Fuzz` workflow is green for seven consecutive nightly runs, one green run per target per night.
- Each run covers at least the nightly budget (900 s per target).
- No open crash artifacts unless triaged as non-security with a fix or a documented non-issue.
- Local soak evidence is recorded below so a first-time reviewer can see the fuzzers produce coverage instead of crashing.

### C. Mobile device validation

- `integration_test/pq_wrap_test.dart` passes on a physical iOS device and a physical Android device, not only on the desktop test host.
- Legacy wraps still decrypt on the same devices.
- Reader key material remains in Keychain and Keystore, and the module exposes nothing beyond `memory`, `pq_alloc`, `pq_dealloc`, `pq_unwrap`, `pq_wrap`, `pq_mlkem_public_key`.

### D. Rollback rehearsal

- A namespace has been moved to hybrid-only and then relaxed again on a non-production network.
- Writers that only produce Ed25519 entries are confirmed blocked while enforced, and working again after the relax version lands.
- The rehearsal record names the namespace, the two ruleset versions, and the block heights.

The mechanism is exercised by `cargo test -p citizen-ledger pq_enforcement_rollback_rehearsal`, which moves `audit.procurement` from v2 (hybrid required) to v3 (relaxed) and checks both directions. That test satisfies the mechanism half; the localnet run adds the network half.

## Running the gates

```bash
# Gate B: local soak of one target (nightly runs the same commands on a schedule)
cd citizen-protocol
cargo +nightly fuzz run hybrid_wrap -- -max_total_time=60 -rss_limit_mb=4096

# Gate C: device validation, once per platform
cd wallet/mobile
flutter test integration_test/pq_wrap_test.dart -d <device-id>

# The guard that keeps enforcement honest
cargo test -p citizen-node pq_enforcement_requires_readiness_signoff
```

## Validator rollout is atomic

Hybrid commit proofs and Ed25519 commit proofs are assembled differently, so a mixed validator set cannot finalize a block. The node rejects such a configuration at startup (`validate_signing_scheme_consistency`). A network migrates to hybrid validators in one coordinated rollout, not validator by validator, until mixed quorum aggregation exists.

## Staged flip

1. Pick one low-risk namespace and confirm every writer already emits hybrid entries over `citizen.entry.v2`.
2. Submit the ruleset version that adds `require_signature_scheme` with `"scheme": "hybrid-ed25519-mldsa65"`. Governance approval needs validator readiness attestations, which is why the rule handlers must be attested first.
3. Watch `require_signature_scheme` rejections for one full day. Any nonzero trend means a writer is still classical-only; revert with a relaxed version before proceeding.
4. Repeat namespace by namespace. Record each flip in the status file's `enforced_namespaces` list in the same change as the config update.
5. Only after every namespace that stores long-lived records is enforced should the protocol consider rejecting classical-only signatures by default.

## Recorded evidence

| Gate | State | Evidence |
|---|---|---|
| Audit | pending | not yet commissioned |
| Fuzz soak | in progress | local 60 s and 300 s soaks per target with zero crashes (18,727,436 / 13,704,099 / 3,409,987 runs in the 300 s round); nightly cron not yet observed for seven runs |
| Mobile device validation | passed | Android: `flutter test integration_test/pq_wrap_test.dart` on an MTN NX1 (Android 16, arm64). iOS: the same vector unwrapped on an iPhone 17 (iOS 27.3) with the release probe (`lib/main_pq_probe.dart`), reported as `PQ_PROBE_RESULT OK`; the probe is used because Flutter's VM service cannot attach to this device, and it records its verdict inside the app container. The iOS run required local-only environment changes that are not part of this change set: raising the pod and Runner deployment targets to 15.0 for Xcode 27 and refreshing the embedded provisioning profile. Beyond the vector test, the full submission loop was verified on the Android device (2026-12-09): a phone wallet signed an onboarding payload through the relay, the finalized entry carried a hybrid wrap addressed to the wallet's own reader, and the phone decrypted it on-device with its auto-derived reader key material; see `docs/POST_QUANTUM.md` (Vectors and verification) |
| Rollback rehearsal | mechanism validated | `cargo test -p citizen-ledger pq_enforcement_rollback_rehearsal` moves `audit.procurement` to v2 (hybrid required, classical blocked, hybrid accepted) then v3 (relaxed, classical accepted again); a live localnet run is still recommended before the production flip |

Update this table and `config/pq/enforcement-status.json` in the same commit whenever a gate changes state.
