# Citizen Auth implementation plan

Goal: one protocol, three carriers, end-to-end hybrid post-quantum, no
classical token path in the promoted flow. This plan covers the gaps recorded in
`CITIZEN_AUTH.md`.

## Snapshot: already implemented

| Artifact | Where |
|---|---|
| Wire formats, preimage, verification steps, threat model | `docs/CITIZEN_AUTH.md` |
| TS verifier SDK (challenge, store, verify, session) | `sdk/typescript/src/auth.ts` |
| Browser packaging guards | `sdk/typescript/test/browser-build.test.ts` |
| PQ auth service (hybrid-signed sessions) | `sdk/typescript/examples/auth-service/server.mjs` |
| Cross-language vector (TS signature verified in Rust) | `citizen-protocol/crates/pqsign/tests/auth_vector.rs` |
| Wallet signing primitive (domain + arbitrary message) | `wallet/mobile/lib/data/services/crypto_service.dart` |

## Phase 0: freeze v1 (blocking, half a day)

Decisions to write down before code moves:

1. Origin grammar: web relying parties use `scheme://host[:port]` after
   normalization; non-web relying parties (the desktop window) use a stable
   `app://` identifier. Both verified verbatim inside the signature.
2. Domains: `citizen.auth.login.v1` for challenges, `citizen.auth.session.v1`
   for service sessions. The desktop lock moves off `citizen.mesh.login.v1`.
3. Clock rules: 300 s challenge TTL maximum, 60 s clock skew tolerance.
4. Durable challenge store: SQLite with a `consume` statement that deletes and
   returns in one transaction (burn first). Multi-instance requires this or a
   Redis equivalent.
5. Session revocation: the auth service publishes a hybrid-signed revocation
   list (`/revocations`), entries signed with the service key, refreshed on a
   cadence; relying parties verify it with the SDK.
6. Method names: WalletConnect and in-page both use `citizen_authChallenge`
   and `citizen_authResponse`.

Acceptance: `CITIZEN_AUTH.md` versioned v1 with these decisions and no open
questions left in the contract.

## Phase 1: the authenticator (the current blocker)

Files: `wallet/mobile/lib/...`, `citizen-mesh/desktop/src-tauri/src/main.rs`,
`citizen-mesh/desktop/src/index.html`.

1. Wallet: `signAuthMessage(wallet, origin, challenge, domain)` composing
   `origin || 0x00 || challenge` and signing under `citizen.auth.login.v1`.
   Unit test against the committed vector.
2. Desktop QR: add `origin` (`app://citizen-mesh-desktop`) and
   `expires_at_ms`; verification builds the same preimage and rejects a
   response whose `origin` differs; the challenge slot records expiry.
3. Phone lock flow: read `origin` from the QR, include it in the response, sign
   the composed message. Keep a one-release legacy branch for old QRs, remove
   it after the desktop ships.
4. Tests: desktop verifier test already exists (`login_signature_binds_the_challenge_and_the_wallet`);
   extend it with the origin preimage and a wrong-origin negative. Dart test
   with the same vector bytes.

Acceptance: phone unlocks the desktop end to end on the new preimage; a
response signed for another origin is refused; the audit/status lines still
name the wallet tail.

## Phase 2: the other two carriers

1. Wireless: register the two methods in the mobile wallet request processor;
   a dApp fixture in `sdk/typescript` proves the same response verifies.
2. In-page: `window.citizen.request` handles the same methods; demo page in
   `sdk/typescript/examples/browser-demo`.
3. Conformance: one fixture directory consumed by Rust, TypeScript and Dart
   tests, including origin normalization edge cases (case, default ports,
   trailing slash, IPv6 hosts).

Acceptance: all three carriers produce responses that verify with the same
fixture set across Rust, TS and Dart.

## Phase 3: relying-party hardening

1. Durable store implementation behind the `ChallengeStore` interface
   (SQLite), with a test proving two processes cannot both consume a code.
2. Session revocation list endpoint plus SDK helper
   (`verifyRevocationList`), and the service refusing revoked DIDs.
3. Session token claims review: `jti`, issuer key rotation plan, max lifetime.
4. Rate limits (per IP and per client), uniform error bodies, audit lines.

Acceptance: restart the service mid-flow and nothing replays; a revoked DID
cannot mint a session after its list refreshes.

## Phase 4: adoption and operations

1. Package the service (container + config), document TLS (PQ groups where the
   proxy supports them), backups, and the issuer key custody story.
2. Integration guide with three snippets: OIDC-free service, WalletConnect dApp,
   in-page provider.
3. Security review checklist: phishing by relayed challenge, origin display in
   the wallet, replay, clock skew, key rotation, phishing-resistant UX.
4. Drills: expire a service key and rotate it; revoke a session and prove the
   relying party rejects it.

## Sequencing and effort

| Phase | Effort | Unblocks |
|---|---|---|
| 0 | half a day | Everything else |
| 1 | 2 to 3 days | First real end-to-end login with the phone |
| 2 | 3 to 4 days | Partner integration without custom crypto |
| 3 | 2 to 3 days | Production operation |
| 4 | 2 to 3 days | External adoption |

## Risks

- Changing the desktop login preimage is a coordinated wallet release; keep the
  legacy branch for one release and refuse new-format responses from old
  wallets explicitly.
- ML-DSA verification in browsers costs milliseconds and bundle size; measure
  before promising a browser-only path (the service keeps it server-side).
- The service is a trust anchor (sessions); its key custody is as important as
  the wallet's and must be documented as such.
