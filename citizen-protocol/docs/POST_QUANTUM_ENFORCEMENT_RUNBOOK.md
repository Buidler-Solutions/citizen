# Requiring hybrid signatures in a namespace

`require_signature_scheme` gates a namespace on the signature scheme an entry carries. It is the enforcement lever for the post-quantum migration: a namespace without the rule accepts both Ed25519 and hybrid entries, and adding the rule makes the namespace hybrid-only from the next block on.

## Rule shape

```json
{
  "name": "require_signature_scheme",
  "config": { "scheme": "hybrid-ed25519-mldsa65" }
}
```

The rule reads the scheme from the signature itself (`hybrid-ed25519-mldsa65:<hex>` or a bare hex Ed25519 value) and rejects a mismatch before any cryptographic check runs:

- a bare hex or `ed25519:<hex>` signature in a hybrid namespace fails with `namespace requires signature scheme 'hybrid-ed25519-mldsa65' but entry uses 'ed25519'`;
- an unknown configured scheme fails closed when the namespace is bootstrapped;
- after the scheme check passes, normal submission verification still runs, so a hybrid label with a stripped or tampered ML-DSA half fails with `hybrid signature verification failed`.

Because the scheme label is bound into the preimage (`domain || 0x00 || label || 0x00 || message`), a valid Ed25519 signature cannot be relabelled as hybrid, and removing the ML-DSA half never verifies.

## Rollout

1. Confirm the writers already emit hybrid signatures for this namespace. Authors sign with `did:key:hybrid-ed25519-mldsa65:...` and `citizen.entry.v2`; the wallet surfaces expose ledger-verifiable hybrid signing.
2. Publish every validator's `hybrid_public_key` in its TOML so peers hold the key material needed for verification and commit proofs.
3. Submit the namespace update as a governance proposal containing the rule above. Namespace activation readiness already blocks approval when a validator has not attested the rule handlers it needs.
4. Watch the rejection reasons after activation. `require_signature_scheme` failures surface as `ValidationFailed` with the scheme mismatch message, so a mixed-scheme writer pool shows up immediately rather than silently.

## Verification checklist

- Submit one Ed25519 entry and confirm it is rejected with the scheme mismatch message.
- Submit one hybrid entry signed over `citizen.entry.v2` and confirm it is accepted.
- Tamper the ML-DSA half of a hybrid signature and confirm it is rejected.
- Confirm the API envelope path accepts the same hybrid signer (single-signer envelopes reach ledger verification).

The ledger test `downgrade_attempts_against_hybrid_namespace_are_rejected` covers the first three cases, and `require_signature_scheme_enforces_configured_scheme` covers acceptance.

## Rollback

Namespace rules are versioned. To relax enforcement, submit a new ruleset version without `require_signature_scheme`. Entries already committed under the hybrid-only rule stay valid because verification is part of submission, not of later reads.
