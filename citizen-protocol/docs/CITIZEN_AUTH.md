# Citizen Auth (draft v0.1)

An authentication protocol where the Citizen wallet is the authenticator and a
hybrid post-quantum signature is the proof. Transport agnostic: the same
challenge and response travel over WalletConnect, the mesh QR handoff, or the
in-page provider.

Status: draft. The wallet, the signing primitive and the carriers exist; the
protocol as specified here does not. Sections marked REQUIRED are what a
relying party must not ship without.

## Terms

- **Authenticator**: the Citizen wallet (mobile, browser, desktop). Holds the
  private key and shows the approval UI.
- **Relying party (RP)**: the service that wants to authenticate the user.
- **Carrier**: how bytes move. WalletConnect relay, the mesh QR handoff
  (LAN, public edge, USB), or an in-page provider. Carriers are untrusted for
  authenticity.
- **Origin**: the RP's canonical web origin, `scheme://host[:port]`, lowercase
  scheme and host, no trailing slash. Ports other than the scheme default are
  included.

## Identity

- DID: `did:key:hybrid-ed25519-mldsa65:<public key hex>`, self-contained, no
  registry lookup required.
- One DID per key. `did:key` cannot rotate, so rotating a wallet key means a new
  DID plus a re-link of whatever credentials point at the old one.
- The wallet signs with both Ed25519 and ML-DSA-65; the scheme label is part of
  the signature (see the signing preimage below). Classical downgrade is not
  permitted.

## Challenge and response

REQUIRED: origin binding. A signature that does not cover the origin can be
relayed by a phishing RP to another RP.

### AuthRequest (RP to authenticator)

```json
{
  "format": "citizen-auth-challenge/v1",
  "challenge": "64 hex characters, 32 random bytes",
  "origin": "https://app.example.gov",
  "rp_name": "Example Benefits Portal",
  "issued_at_ms": 1765000000000,
  "expires_at_ms": 1765000060000
}
```

- `challenge` is single use. It is not a secret (a QR or a URL may carry it);
  the signature over it is the credential.
- `origin` is mandatory. The authenticator MUST display it in the approval UI
  and MUST derive the signed preimage from it, so an RP that receives a
  response for its own origin can detect a relayed challenge by mismatch.
- `expires_at_ms` SHOULD be no more than 300 seconds after issue.

### AuthResponse (authenticator to RP)

```json
{
  "format": "citizen-auth-response/v1",
  "wallet_did": "did:key:hybrid-ed25519-mldsa65:...",
  "challenge": "the challenge that was signed",
  "origin": "https://app.example.gov",
  "signature": "hybrid-ed25519-mldsa65:<hex>"
}
```

### Signed preimage

The existing primitive builds `domain || 0x00 || scheme_label || 0x00 ||
message`. Citizen Auth uses domain `citizen.auth.login.v1`, scheme label
`hybrid-ed25519-mldsa65`, and:

```
message = origin || 0x00 || challenge
```

Neither field may contain a 0x00 byte, so the encoding is unambiguous. Origin
first means a response signed for one origin cannot verify as another, even if
an attacker swaps the challenge field order or reuses the challenge.

## RP verification (REQUIRED steps, in order)

1. Parse the response; reject unknown `format` versions.
2. Reject if `origin` differs from the origin the RP issued for (exact string
   match, after normalization).
3. Reject if `challenge` is not the one issued for that origin, if it was
   already consumed, or if `issued_at_ms + expires_at_ms` has passed.
4. Resolve `wallet_did` to a hybrid public key (`did:key` embeds it).
5. Verify the hybrid signature over `citizen.auth.login.v1` and the preimage
   above. Both halves must verify against the scheme label.
6. Burn the challenge before returning success, so a replay cannot race it.
7. Only now mint the session.

Failures are uniform to the client (`401 invalid sign-in`) and detailed only in
server logs; the response must not reveal which step failed.

## Sessions

The signed challenge authenticates once; it is not a session.

- The RP mints a short lived session token after step 6: opaque server session
  or a signed JWT, its choice. Bind it to the wallet DID and the origin.
- Default lifetime 12 hours or less for privileged surfaces; refresh via a new
  challenge, not a long lived refresh token, unless the RP already runs a
  refresh infrastructure it trusts.
- Logout revokes the session server side. Revoking the wallet (network ban,
  rotation) does not revoke sessions by itself; the RP must check its own
  revocation list at session refresh.

## Carriers

**WalletConnect v2.** The wallet already answers WC requests and treats them
identically to in-page requests. Define method names `citizen_authChallenge`
(request) and `citizen_authResponse` (result), both carrying the JSON above as
a UTF-8 string. Caveat: WC session confidentiality is classical (X25519/AES),
so authenticity MUST come from the hybrid signature. Never accept a WC session
identity as the credential.

**Mesh QR handoff.** The existing `citizen-mesh-login/v1` QR gains `origin` and
`expires_at_ms`; the desktop verifies exactly like any RP. This is the offline
carrier: LAN, public edge or USB, no third party.

**In-page provider.** `window.citizen.request({ method: "citizen_authChallenge",
params: [...] })` returns the AuthResponse. The page origin is the `origin`.

## Multi-device and keys

v0.1 constraint: one device key equals one DID. Sharing a DID across devices
means sharing a private key, which the model forbids. Multi-device support
requires either a wallet-managed key document (a `did:web` style DID with
several verification keys and rotations) or a linking credential that binds
per-device DIDs. Until that exists, document the limitation: a new phone is a
new identity unless the mnemonic is restored onto it, and then the old phone
must be wiped.

REQUIRED before multi-device ships: a `kid` in the response, a DID document
with several keys, per-key revocation, and recovery that survives a lost device
without sharing secrets.

## Recovery

- Mnemonic backup exists in the wallet today (mandatory backup flow).
- RECOMMENDED: a guardian policy (n-of-m trusted contacts or devices) for
  social recovery, because "write down 24 words or lose the account" is not
  acceptable for a citizen facing login.
- Recovery must rotate keys and re-link credentials; it is not a re-sign of the
  old DID.

## Threat model

| Threat | Mitigation |
|---|---|
| Phishing by relaying a challenge to another RP | Origin in the signed preimage and shown in the approval UI |
| Replay of a captured response | Single use challenge, short expiry, burn before success |
| Carrier compromise (relay, coordinator, LAN) | Carrier carries; only the hybrid signature authenticates |
| Classical downgrade | Scheme label pinned inside the signature preimage |
| Wallet theft with the device unlocked | Platform biometric gate before signing, plus remote device revocation |
| Malicious RP collecting identities | The wallet shows the origin and remembers approvals; RPs see the DID, no personal data by default |
| Lost device | Mnemonic restore or guardian recovery, followed by rotation |

## Implemented today vs required

| Piece | State |
|---|---|
| Hybrid DID and signatures | Implemented (`citizen-pqsign`) |
| Domain separated challenge signing | Implemented (`citizen.mesh.login.v1`, entry domains) |
| Single use challenge, burn on success | Implemented for the desktop lock |
| QR handoff over LAN, mesh and USB | Implemented and tested |
| WalletConnect and in-page carriers | Implemented (mobile wallet, `wallet/browser`) |
| Origin binding | Verifier side implemented; the desktop QR still signs `challenge` only |
| `citizen.auth.login.v1` challenge format | Implemented in the TypeScript SDK (`src/auth.ts`) |
| Session minting, refresh, logout | Token minting and verification implemented in the TypeScript SDK; no RP ships it yet |
| Multi-device keys, `kid`, did document | Not implemented |
| Guardian recovery | Not implemented |
| RP SDK | TypeScript verifier implemented at `sdk/typescript/src/auth.ts`; Rust and Dart verifiers not packaged |
| PQ auth service (sessions) | Reference implementation at `sdk/typescript/examples/auth-service/server.mjs`, hybrid-signed sessions, verified by the SDK |

The TypeScript module (`issueChallenge`, `MemoryChallengeStore`,
`verifyAuthResponse`, `mintSessionToken`, `verifySessionToken`) is the
reference verifier: origin normalization, the exact preimage, single use
consumption before verification, and uniform failure answers.

## Test vectors

`sdk/typescript/test/fixtures/auth-vector.json` is the committed vector:
origin, challenge, wallet DID, the exact signed message bytes, and a signature
produced by the TypeScript SDK with fixed seeds. The Rust side verifies it in
`citizen-protocol/crates/pqsign/tests/auth_vector.rs`, and the same test proves
an origin swap fails. Any drift in either SDK breaks one of those two tests.

## Reference service: end-to-end PQ sessions

Adoption means verifying hybrid signatures. A relying party that cannot verify
ML-DSA cannot consume the service, and that is deliberate: no classical token
path is offered by default.

`sdk/typescript/examples/auth-service/server.mjs` is the reference service:

- `GET /keys` publishes the issuer's hybrid public keys (Ed25519 and ML-DSA-65),
  the session signing domain, and the assurance label `urn:citizen:auth:pq`.
- `GET /authorize` issues a challenge bound to the client origin and renders the
  approval page.
- `POST /approve` consumes the challenge (single use, burn first), verifies the
  wallet response with the SDK, and redirects with a 60 second single-use code.
- `POST /token` exchanges the code for a session token in the form
  `base64url(claims) "." hybrid-signature`, signed by the service under
  `citizen.auth.session.v1`. The relying party verifies it with `verifyHybrid`
  from the SDK, exactly as it verified the wallet signature. There is no RS256
  and no JWKS.

Claims: `iss` (the service), `aud` (the client origin), `sub` and `did` (the
wallet DID), `auth_time`, `iat`, `exp`, and `acr = urn:citizen:auth:pq`.

### Authentication is not authorization

The protocol decides who signed in. Whether that wallet may enter is the
relying party's policy, and it is enforced after verification:

- `allowedDids`: an exact allowlist for a closed deployment.
- `authorizeDid`: a policy hook called with the verified DID.
- For a KYC service the right check is the Citizen registry or a KYC
  credential, not a static list; the reference service calls the hook, and the
  hook queries the registry.

The reference service refuses a verified but unauthorized wallet with a
distinct `403 wallet is not authorized`, which is honest (the signature was
valid) and still reveals nothing about keys.

An OIDC shim would reintroduce classical RS256/ES256 tokens. It is explicitly
out of scope for this protocol: partners that need OIDC can run their own token
exchange, but that leg is theirs to own and is not presented as PQ.

## Open questions

1. Whether the first RP SDK should be the desktop app itself (it already
   verifies hybrid challenges) or a standalone TypeScript package for partners.
2. Whether `expires_at_ms` belongs in the signed preimage too, or only in the
   request (the challenge is single use either way).
3. Whether the service should publish a session revocation list (per DID or
   per session), and who may revoke.
