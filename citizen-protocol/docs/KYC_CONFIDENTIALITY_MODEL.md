# KYC confidentiality model

This document defines how Citizen handles the personal data in an identity (KYC) submission: what is confidential, where it lives, who can read it, and what the remaining exposure is. It matches the implementation in `crates/ledger` (`kyc_verification_policy`), `crates/api` (KYC routes), `election-admin` (civic administrator console), and `wallet/mobile` (citizen submission).

## What the ledger requires

The `identity.kyc` namespace enforces:

- `SUBMIT_KYC` is a self-submission: `object_id` must equal `author`, and the entry must carry a valid author signature.
- Encrypted submissions (`privacy_flag: true`) must carry `ciphertext_hex`, `nonce_hex`, and `payload_commitment`.
- An encrypted submission **must not contain** cleartext `full_name` or `address` in the payload. The ledger rejects such entries, so a wallet bug cannot silently leak PII on-chain.
- One active submission per DID; a new submission is allowed only after `REVOKE_KYC`.
- `APPROVE_KYC` and `REVOKE_KYC` are restricted to civic administrators (`civic.admin` `ASSIGN_ADMIN`, minus revoked admins, or the admin-registry contract).

## What the wallet writes on-chain

The mobile wallet submits entries shaped like this:

| Field | Content | Confidential? |
|---|---|---|
| `payload.schema_version`, `payload.submitted_at` | Bookkeeping | No |
| `payload.wrap_context` | `<entry_id>:<admin_reader_did>` | No |
| `payload.hybrid_author_x25519_public_key` | The wallet reader's public key | No (public key) |
| `payload.key_wrapped_secrets[0]` | `reader_id`, `wrapped_dek`, `wrap_algorithm` | No (wrapped key material) |
| `ciphertext_hex` | ChaCha20-Poly1305 ciphertext of the PII JSON | **Yes, encrypted** |
| `nonce_hex` | 12-byte payload nonce | No |
| `payload_commitment` | `sha256:<hex>` of the ciphertext | No (commitment only) |
| `authorized_readers` | The civic admin reader DID | No |
| `consent_receipt` | Subject DID, ciphertext hash, policy ref, grant and expiry timestamps, authorized reader | No |

The identity fields (`full_name`, `address`, optional `date_of_birth`) exist only inside the ciphertext. Plaintext is never persisted on the device: the verify dialog holds it in memory, and the field controllers are cleared after a successful submission.

## How the key material works

- The wallet generates a fresh 32-byte DEK per submission and encrypts the PII JSON with ChaCha20-Poly1305.
- The DEK is wrapped once, for the civic administrator only, with the hybrid `x25519-mlkem768-hkdfsha256-xchacha20poly1305` construction:
  - X25519 ECDH between the wallet reader secret and the administrator's published X25519 public key.
  - ML-KEM-768 encapsulation against the administrator's published ML-KEM-768 public key.
  - HKDF-SHA256 over both shared secrets plus the ML-KEM ciphertext, bound to `wrap_context` and the reader DID.
- The administrator publishes both public keys in `civic.admin` via `SET_KYC_PUBLIC_KEY` (`kyc_encryption_public_key`, `kyc_mlkem_public_key`). Only public keys are published.
- Because the wrap binds the entry id and the reader DID, a wrap copied from one entry cannot be replayed against another context, and a stripped or relabeled post-quantum component fails closed.
- The hybrid construction means an adversary must break both X25519 and ML-KEM-768 to recover the DEK, so recorded ciphertext resists harvest-now-decrypt-later.

## Person reference and voting

`APPROVE_KYC` carries a `person_ref` issued by the administrator: a hash of the
verified identity document, salted by the registrar. It is not the document
number, but it is unique per person, and the ledger refuses a second approval
that reuses it. Ballot policies resolve the author's `person_ref` and reject a
second ballot from any other wallet with the same reference, which is what makes
one person equal to one vote. Wallets controlled by the same person are
therefore linkable through that reference; the alternative (zero-knowledge
nullifiers) is not implemented today.

## Read path

Only the administrator can decrypt: the console unwraps the DEK with its private X25519 secret and ML-KEM seed (`election-admin/src/kycCrypto.ts`), derives the same wrap key from the recorded context, and decrypts the payload locally in the browser. The API and explorer expose ciphertext only.

## Consent and lifecycle

- Each submission embeds a consent receipt that binds the subject DID, the ciphertext hash, the reader, the grant time, and a ten-year expiry, so consent travels with the record.
- `REVOKE_KYC` retires a verification without touching the historical ciphertext; the citizen can then submit a fresh encrypted payload.
- The historical ciphertext remains on-chain permanently. Erasure of the underlying PII therefore depends on destroying the administrator key material (or the citizen re-submitting and the deployment applying a retention policy). This is deliberate: an immutable commitment is useful only if its confidentiality does not silently rot.

## Known limits

- The civic administrator key material is held in the console's `localStorage` in the current development build. A production deployment must move it to an HSM or dedicated key service, with rotation and split custody.
- Localnet transports (relay, explorer, node) are HTTP. Production requires TLS on every hop that carries a ciphertext or an unsigned payload.
- The plaintext lives in wallet and console memory while the user works. Neither application persists it, but memory inspection on a compromised device remains possible.
- Formal validation and audit of the hybrid wrap implementation are tracked in `docs/POST_QUANTUM.md`; this document does not claim certification.
