# citizen-certificates

A **standalone Citizen protocol demonstration app**: an encrypted-certificate
submission system (recipient name, certified by, certification content, PDF
attachment) with **chain-only storage — no database, no imports from other
monorepo apps**. Everything it needs is `node:crypto` + the Citizen node's
HTTP API.

Surfaces:

- **`/`** — informative demo landing (NFT-style certificate showcase) for
  signed-out visitors: explains how the app issues, seals, and wallet-gates
  certificates on the Citizen protocol. After the wallet handshake
  (ed25519 challenge login via `ctzn_signAuthChallenge`) the hero swaps for
  the holder's certificate console, where they query/decrypt the
  certificates issued to their wallet's x25519 reader key
  (`did:key:x25519:…`).
- **`/admin`** — admin console, gated to the configured admin signer DID.
  Issues certificates, lists every commitment, and decrypts as the assigned
  admin reader. Default admin assignment (overridable via env):
  - admin signer `did:key:ed25519:f0481295842742b61db58ad33c721f7f61c273e58c837804b5126ea4946b40ad`
  - admin reader `did:key:x25519:0db0fbd8172fac061e7c1ada32975f5935bf6113168dd3f8a5994492c364ed53`

It replicates the landing-page onboarding form's privacy architecture in a
decoupled surface:
- **Sealed form fields** ride a runtime envelope into the same
  `forms.commitment` namespace used by the landing page (writers
  `forms.commitment`, required payload fields `data_hash` +
  `encrypted_form_url`), sealed with chacha20-poly1305 under a fresh DEK.
- **Per-reader DEK wraps** use the byte-exact landing-page hybrid scheme
  (X25519 ECDH → sha256 wrap key, deterministic nonce bound to
  shared secret ‖ DEK ‖ wrap context), so authorized readers decrypt across
  both apps.
- **Sealed PDF attachment** rides the node's off-chain encrypted files API
  (consent receipt → file intent → ciphertext upload → manifest-bound
  commit) under its **own `certificates.files`** namespace — deliberately
  not `treasure.files`, since this app shares nothing with the treasure-hunt
  demo beyond the node itself.

## Run

```bash
cd certificates
npm install            # typescript + @types/node only (dev deps)
npm start              # http://127.0.0.1:7790 (Node ≥ 24 strip-mode TS)
```

Defaults target a local triolet node at `http://127.0.0.1:8091`. The node
config must include the `certificates.files` namespace (see
`citizen-protocol/config/triolet/validator-*-tn.toml`) with
`api_offchain_encrypted_files_v1_enabled = true`.

## HTTP surface

| Route | Purpose |
| --- | --- |
| `GET /` | Public user webapp (wallet login, my certificates, decrypt) |
| `GET /admin` | Admin console (admin wallet only: issue, list all, decrypt) |
| `GET /api/health` | App + node health, namespace + admin assignment summary |
| `POST /api/auth/challenge` | Issue ed25519 wallet-login challenge |
| `POST /api/auth/verify` | Verify wallet signature, mint HMAC session cookie |
| `POST /api/auth/logout` / `GET /api/auth/session` | Session lifecycle |
| `POST /api/certificates` | Submit (legacy/E2E path, multipart or JSON with `pdf_base64`) |
| `GET /api/certificates` | Public commitments listing |
| `POST /api/certificates/:id/decrypt` | Reader-private-key decrypt (E2E demo path) |
| `GET /api/my/certificates` | Session wallet's certificates only |
| `POST /api/my/certificates/:id/decrypt` / `…/pdf` | Session user decrypt / PDF download |
| `POST /api/admin/certificates` | Admin: issue a certificate (may set `recipient_reader_did`) |
| `GET /api/admin/certificates` | Admin: list all |
| `POST /api/admin/certificates/:id/decrypt` / `…/pdf` | Admin decrypt as assigned admin reader |
| `POST /api/admin/certificates/:id/readers` | Admin: grant an extra decryptor (re-seal amendment) |

## Blockchain explorer links

Both surfaces link every commitment to the explorer (`CERT_EXPLORER_URL`):

- **entry_id** → `/entry/<entry_id>`
- **data_hash** → `/data-hash?q=<sha256:…>` (payload-commitment lookup)
- **block** → `/blocks/<height>` ("stored in" column)

Block placement is derived from the chain itself — no database: the submit
response surfaces the receipt's `finality.block_height`/`block_hash`, and
listings walk the node's `/blocks` endpoint (newest→oldest) to map each
entry_id to the block that stored it.

## Access-control model

- **Wallet login** = ed25519 challenge-response; the server never sees key
  material, only verifies the signature against the claimed
  `did:key:ed25519:…` and mint an HMAC session cookie.
- **Admin** = session signer did equals `CERT_ADMIN_SIGNER_DID`.
- **User queries** = entries whose `authorized_readers` include the wallet's
  `did:key:x25519:…` reader did (shared by the wallet at login).
- **Admin reader** is wrapped on every submission; **recipient readers** are
  wrapped when the issuer provides the recipient's reader did.
- Decryption for webapp sessions uses the **author path**: the server is the
  sealing X25519 author, so it can open the per-reader wraps it created once
  access control authorizes the requester (same trust posture as the
  treasurenet clue-delivery flow — sealed at rest everywhere, but the backend
  can decrypt; the reader-private-key endpoint remains the true E2E path).

### Granting an additional decryptor (re-seal amendment)

The chain is append-only, so a grant does **not** mutate the original entry:

- `POST /api/admin/certificates/:id/readers` with `{"reader_did":
  "did:key:x25519:<64hex>"}` re-seals the **same fields + same PDF**
  (off-chain ciphertext untouched) under the extended reader set and submits
  an **amendment entry** whose payload carries `amends_entry_id`.
- Listings show only the **latest version per lineage**; superseded entries
  stay on chain for audit and remain admin-decryptable by entry id.
- Reader public keys are sealed inside the encrypted fields at submit time,
  so re-seals can recover keys even for arbitrary (non-DID) reader ids.
- Refusals: 422 if the entry was sealed by a different author key; 409 if the
  entry is already amended (points at the amendment) or the reader is already
  authorized.

## Configuration

| Env | Default | Meaning |
| --- | --- | --- |
| `PORT` | `7790` | HTTP listen port |
| `CERT_NODE_URL` | `http://127.0.0.1:8091` | Citizen node base URL |
| `CERT_RUNTIME_KEY_HEX` | required | Ed25519 signing key for envelopes/consent (`openssl rand -hex 32`) |
| `CERT_AUTHOR_X25519_PRIVATE_KEY_HEX` | required | Persistent X25519 sealing-author key for author-path decrypt (`openssl rand -hex 32`) |
| `CERT_ADMIN_SIGNER_DID` | `did:key:ed25519:f04812…` | Admin wallet signer DID gating `/admin` |
| `CERT_ADMIN_READER_DID` | `did:key:x25519:0db0fb…` | Admin reader identity wrapped on every submission |
| `CERT_SESSION_TTL_SECONDS` | `43200` | Wallet session lifetime |
| `CERT_EXPLORER_URL` | `http://127.0.0.1:8885` | Explorer base URL for entry/data-hash/block links |
| `CERT_READER_X25519_PUBLIC_KEYS_JSON` | `{}` | Server-side authorized readers `{"id":"<64-hex>"}` |
| `CERT_MAX_PDF_BYTES` | `10485760` | PDF size cap (also capped by namespace policy) |
| `CERT_CONSENT_TTL_SECONDS` | `31536000` | Consent receipt lifetime |

Readers may also be supplied per submission (form field / `readers` array);
server-configured and submitted readers are merged.

## Verify

```bash
npm run smoke           # 52-check round-trip against the live app + chain
npm run check           # tsc --noEmit
```

The smoke covers: health, E2E submit + reader-key decrypt (field equality +
PDF byte-equality), wallet auth (challenge → session), admin gate (non-admin
403, unissued-challenge 401, forged-cookie 401), admin issue to a recipient
wallet, user query/decrypt scoping (sees only their certs), missing-PDF
rejection, and the decryptor-grant flow (before-grant invisibility, non-admin
grant 403, bad DID 400, grant 201, amendment identity/readers/block
placement, duplicate 409, grant-vs-superseded 409, second wallet sees and
decrypts the amended cert with byte-identical PDF, original recipient keeps
access, superseded hidden from listings and user-decrypt 403, admin still
decrypts the superseded original).

## Notes

- The `forms.commitment` entry cap is 16384 bytes; sealed fields must stay
  under it (the app rejects oversized submissions instead of failing
  on-chain).
- Storage state lives entirely in the chain + the node's local object store;
  wiping chain data removes all certificate artifacts.
