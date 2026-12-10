# Post-Quantum Login

!!! success "Status"
    Hybrid login is implemented end to end: the relay verifies it, the mobile
    wallet and the browser extension produce it, and the onboarding site
    negotiates it automatically. The relay ships with the policy
    `AUTH_REQUIRE_HYBRID=enrolled`.

Classical login signatures (Ed25519, or secp256k1 for the legacy EVM scheme)
are forgeable by a cryptographically relevant quantum computer. Anyone holding
a public identity could be impersonated. This page documents the replacement:
one signature that carries an Ed25519 half and an ML-DSA-65 half, verified
together.

## What is quantum safe

| Component | Primitive | Status |
|---|---|---|
| Login signature | Ed25519 + ML-DSA-65 hybrid | Post-quantum |
| Relay verification | both halves over a domain separated preimage | Post-quantum |
| Session token | HMAC-SHA256 with a 32+ byte key | Adequate (Grover halves the margin) |
| Encrypted payloads relayed to wallets (KYC, DEK wraps) | X25519 + ML-KEM-768 hybrid | Post-quantum confidentiality |
| Account address | derived from the Ed25519 half | Unchanged by design |
| Legacy EVM login | secp256k1 through `ethers` | Classical only, refused once an address enrols |
| Transport (TLS to the relay) | classical TLS | Recorded traffic stays confidential through the hybrid payload encryption |

!!! note "Why the address is still an Ed25519 hash"
    `ctzn:<sha256(ed25519 public key)[0:40]>` keeps its meaning so existing
    accounts do not migrate. Quantum resistance comes from the verification
    policy: once an address enrols a hybrid key, the verifier requires the
    ML-DSA-65 half and a classical signature is refused even if it is valid.

## Wire format

The layout matches `wallet/browser/src/pqsign.ts`, so the extension and the
mobile WASM module produce identical bytes.

| Item | Layout |
|---|---|
| Public key | `ed25519 (32 bytes) || ML-DSA-65 (1952 bytes)`, hex, 3968 characters |
| Signature | `hybrid-ed25519-mldsa65:` + hex of `ed25519 sig (64) || ML-DSA-65 sig (3309)`, 6769 characters |
| Signing input | `citizen.login.v1` + `0x00` + `hybrid-ed25519-mldsa65` + `0x00` + challenge message |

Both halves sign the same preimage, so a signature that satisfies one half but
not the other is rejected.

## Relay API

| Endpoint | Purpose |
|---|---|
| `POST /auth/challenge` | `{scheme, address, publicKey}` creates the challenge |
| `POST /auth/verify` | `{challengeId, address, signature}` verifies and enrols |
| `GET /health` | reports `requireHybrid`, `hybridEnrolled`, `hybridScheme` |
| `POST /link/sessions/:id/approve` | wallet publishes `account.loginPublicKeyHex` |
| `GET /link/sessions/:id` | dApp reads the account, including the hybrid key |

```json
{
  "scheme": "citizen_hybrid_ed25519_mldsa65",
  "address": "ctzn:1f2e3d4c5b6a7988...",
  "publicKey": "<3968 hex characters>"
}
```

The relay checks that the Ed25519 half of the hybrid key derives the posted
address before creating a challenge, so a key cannot be mixed with a different
account.

## Enrolment and policy

The first successful hybrid verification enrols the key in the relay state
file, which survives restarts. `AUTH_REQUIRE_HYBRID` then controls classical
logins:

| Value | Behaviour |
|---|---|
| `off` | classical logins keep working even after enrolment |
| `enrolled` (default) | classical logins are refused for wallets that hold a hybrid key |
| `always` | classical logins are refused for every wallet (final cutover) |

A refused classical attempt returns `403`:

```json
{ "error": "hybrid login required for this wallet", "policy": "enrolled" }
```

An enrolled address that presents a different hybrid key gets `409` instead of
silently replacing it.

Audit events written to `data/wallet-auth-audit.log`:

| Event | Meaning |
|---|---|
| `hybrid_key_enrolled` | first hybrid login for an address |
| `classical_login_refused` | classical attempt blocked by policy, with scheme and policy |
| `login_key_unavailable` | a wallet paired but could not prepare its hybrid key, with the reason |

## Client flows

### Mobile wallet

- The ML-DSA-65 seed is derived with HKDF-SHA256 over the wallet protocol
  secret, label `citizen.wallet.login.mldsa.v1`, so a mnemonic restore restores
  the login key.
- Signing runs inside the on-device `citizen-pq-wasm` module (`pq_hybrid_sign`),
  which has no imports and takes the message and domain as arguments.
- Pairing publishes the resulting hybrid public key; a failure is reported as
  `loginPublicKeyUnavailable` and shown to the user instead of silently
  downgrading.

### Browser extension

- `wallet/browser/src/loginIdentity.ts` derives the same seed with noble
  hashes, so the phone and the extension share one hybrid identity per
  mnemonic.
- `ctzn_getCitizenSigner` returns `loginPublicKeyHex`.
- `ctzn_signAuthChallenge` accepts `[{ message, scheme }]` and answers with the
  labelled hybrid signature; `[message]` still returns an Ed25519 signature.

### Election admin console

- After the admin check, the console logs into the relay with the strongest
  scheme the wallet offers and shows the result as a header badge: `PQ LOGIN`,
  `CLASSICAL LOGIN` (hover for the reason), or `NO RELAY LOGIN` when the relay
  was unreachable.
- Link pairings read `account.loginPublicKeyHex` from the session; extension
  connections read it from `ctzn_getCitizenSigner`.
- Admin contract signatures (`assign_admin`, `revoke_admin`, `set_kyc_key`) are
  also hybrid, and they are signed through whichever wallet the console is
  connected with, extension or paired phone, because every transport exposes a
  `signChallenge(message, scheme, domain)` used for the contract domain. The
  hybrid key travels with the request as `admin_hybrid_public_key`: the admin registry stores a composite `ed25519 || ML-DSA-65` key
  per admin and requires a hybrid signature over `citizen.contract.v1` once the
  record holds one. Records without a key keep the classical rule until the
  admin enrols, which they do by re-assigning themselves with
  `target_hybrid_public_key` (or a bootstrap key at `configure` time).

  The host verifies the composite key against an explicit public key
  (`host_verify_signature_with_key`) and rejects it unless its Ed25519 half is
  the one the DID names, so a caller cannot verify its own post-quantum key
  against someone else's identity. The classical host path still refuses hybrid
  signatures, which keeps the two rules separate.

  Contract state values are read through a 1 KiB buffer and the SDK bump
  allocator caps a module at 64 KiB, so the registry stores the SHA-256 of the
  admin key rather than the key itself. Every admin action therefore presents
  `admin_hybrid_public_key`; the contract hashes it, compares the commitment,
  and only then verifies the signature. Without that commitment a quantum
  attacker could forge the Ed25519 half and bring its own ML-DSA key.

### Onboarding site

- Takes the hybrid key from the transport (Citizen Link session) or from the
  signer result (extension).
- Requests `citizen_hybrid_ed25519_mldsa65` when the key's Ed25519 half matches
  the account key, otherwise it stays classical.
- The status line names the outcome: `post-quantum signature`, or `classical
  signature` followed by the reason (no key offered, key could not be prepared,
  or key mismatch).

## Key derivation summary

```
BIP39 mnemonic
  -> SLIP-0010 m/44'/930'/0'/0'/0'   (protocol secret, 32 bytes)
       |- Ed25519 signing key        -> did:key:ed25519:... and ctzn: address
       |- X25519 reader key          -> did:key:x25519:...
       |- ML-KEM-768 seed            HKDF-SHA256, citizen.wallet.reader.mlkem.v1
       \- ML-DSA-65 seed             HKDF-SHA256, citizen.wallet.login.mldsa.v1
```

The ML-DSA seed vector `be959d66bf0ab64feb272e39d68d784f41f4e0855fe63b23fc07a0cf991382b9`
for a secret of 32 bytes of `0x07` is pinned in both code bases, so the Dart and
TypeScript derivations cannot drift apart unnoticed.

## Verify it yourself

```bash
# relay verifies both halves and refuses the classical downgrade
cd wallet/backend && npm test

# dashboard of the live relay
curl -s http://127.0.0.1:4499/health | jq '{requireHybrid, hybridEnrolled, hybridScheme}'

# clients
cd wallet/browser && npx vitest run src/loginIdentity.test.ts
cd wallet/mobile && flutter test test/hybrid_login_test.dart
```

## Limits and next steps

!!! warning "Policy is per wallet until the cutover"
    With `AUTH_REQUIRE_HYBRID=enrolled`, a wallet that has never logged in with
    a hybrid key can still log in classically. Only `always` makes the
    requirement global; use it once both the extension and the installed mobile
    builds can sign hybrid.

- Admin actions are hybrid only when the admin record holds a composite key;
  legacy records stay classical until they enrol.
- Deploying the updated registry needs the governance-gated module replacement:
  build `modules/admin-registry-v2`, then run
  `python3 scripts/register_admin_contract.py <ADMIN_DID> --bootstrap-hybrid-key <3968 hex>`
  on the node host. `REGISTER_MODULE` requires one governance approval.
- The legacy `evm` scheme stays classical for compatibility and is refused for
  enrolled addresses.
- Enrolment is stored beside sessions in `data/wallet-auth-state.json`. Back it
  up if you need to keep the enrolled set across a rebuild, or re-enrol by
  logging in with hybrid again.
- The relay is a single instance: sessions, challenges, and the enrolled set are
  process local plus a file. Horizontal scaling needs a shared store.
- Not implemented: a nullifier scheme that would let one person vote once
  without linking that person's wallets on chain. See the civic voting runbook
  for the current person reference model.
