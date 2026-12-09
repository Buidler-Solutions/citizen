# Citizen Link pairing protocol

Citizen Link is the Citizen-native replacement for WalletConnect in this repository. It pairs a web dApp with the Citizen mobile wallet through a small relay we operate ourselves, so no third-party project id, account, or relay service is required.

The relay is implemented by `wallet/backend` and is expected to be deployed behind TLS (for example on a VPS) with `AUTH_PUBLIC_BASE_URL` set to the public origin. The wallet and the dApp only need to reach that origin.

## Roles and secrets

- **dApp**: creates a link session and receives a `dappToken` that authorizes its own session operations.
- **Wallet**: joins by scanning the pairing QR (URL) or pasting the pairing URL, approves the session, and receives a `walletToken` used for pending-request polling and result submission.
- **Relay**: stores session state, request queue, and results. It never sees wallet private keys and never signs anything.

Tokens are bearer secrets bound to one session. Session state is in memory and expires; nothing long-lived is persisted.

## Pairing flow

1. dApp `POST /link/sessions` with `{ dapp: { name, url, icon? }, methods: string[] }`.
   Response: `{ sessionId, pairingUrl, dappToken, expiresAt }`.
2. dApp renders `pairingUrl` as a QR code (and as copyable text).
3. Wallet scans the QR. The URL shape is `<relay>/pair/<sessionId>`.
4. Wallet `GET /pair/<sessionId>` to show the approval prompt: dApp origin, requested methods, expiry.
5. Wallet `POST /link/sessions/:id/approve` with
   `{ account: { address, did, publicKey }, reader: { did, x25519PublicKeyHex, mlkemPublicKeyHex } }`.
   Response: `{ walletToken, expiresAt }`. The session moves to `active`.
6. dApp polls `GET /pairing/sessions/:id` (or watches its own token-protected status) until `active`.

## Request flow

1. dApp `POST /link/sessions/:id/requests` with `{ method, params }` and `Authorization: Bearer <dappToken>`.
   Response: `{ requestId, expiresAt }`.
2. Wallet polls `GET /link/sessions/:id/pending` with `Authorization: Bearer <walletToken>`.
   Response: `{ requests: [{ requestId, method, params }] }`.
3. Wallet processes each request locally (the same handlers used for WalletConnect sessions) and posts
   `POST /link/sessions/:id/requests/:requestId/result` with `{ result }` or `{ error }` and the wallet token.
4. dApp long-polls `GET /link/sessions/:id/requests/:requestId?wait=25` with the dApp token.
   Response: `{ status: "pending" }` on timeout, or `{ status: "completed", result }` / `{ status: "error", error }`.

Requests are single-use and expire with the session.

## Methods

Same names and payloads as the WalletConnect namespace so wallets and dApps share one contract:

| Method | Params | Result |
|---|---|---|
| `ctzn_getCitizenSigner` | `[]` | `{ did, verifyingKey, algorithm }` |
| `ctzn_signAuthChallenge` | `[message]` | `{ signer, verifyingKey, signature, algorithm, signatureEncoding }` |
| `ctzn_signCitizenTx` | `[payload]` | `{ signer, verifyingKey, signature, signingPayload, payloadHash, algorithm, signatureScope }` |
| `ctzn_getEncryptionPublicKey` | `[]` | `{ readerDid, publicKeyHex, mlkemPublicKeyHex, algorithm }` |
| `ctzn_getKeyMaterial` | `[]` | `{ signer: {...}, reader: {...} }` |
| `ctzn_decryptTransaction` | `[{ authorPublicKeyHex, ciphertextHex, nonceHex, wrappedDekHex }]` | `{ plaintext, plaintextJson }` |

## Lifecycle and security

- Session TTL defaults to 10 minutes (`AUTH_LINK_TTL_MS`), requests to 2 minutes.
- The QR only carries the session id, never a secret. Pairing is single-use: the first successful approve wins, later approvals are rejected.
- Only the dApp token can enqueue requests, so a leaked pairing URL cannot forge requests.
- Only the wallet token can post results, so a dApp cannot answer its own requests.
- Every state transition is written to the backend audit log (`pairing_*` / `link_*` events).
- The wallet shows the dApp origin and method list before approval, and the relay rejects operations once the session expires or is disconnected.

## Differences from WalletConnect

- No third-party relay, no project id, no cloud account.
- HTTP JSON long-polling instead of a JSON-RPC over WebSocket relay, which trades multiplexing for simplicity and self-hosting.
- Session tokens are relay-issued bearer tokens scoped to one session, instead of symmetric keys negotiated on pairing.
- The method namespace stays Citizen-specific (`ctzn_*`) on both transports, so the wallet code path is shared.
