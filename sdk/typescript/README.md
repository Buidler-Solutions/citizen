# Citizen TypeScript SDK

> Status: ✅ Working and ready for dApp builders.

TypeScript-first Node.js/browser client library for dApps that need to trigger the Citizen browser wallet extension for signing, submit signed CITIZEN runtime transactions (`LedgerEntry` wrapped in `SignedEnvelope`), and fetch deterministic receipts.

## Install

From npm (published package):

```bash
npm install @citizen-protocol/typescript-sdk
```

For local development in this repository:

```bash
cd sdk/typescript
npm install
```

## Browser wallet flow (recommended for dApps)

```ts
import { CitizenNodeClient } from "@citizen-protocol/typescript-sdk";

const client = new CitizenNodeClient({
  baseUrl: "http://127.0.0.1:8080",
  apiKey: process.env.NEXT_PUBLIC_CITIZEN_API_KEY
});

// Uses window.citizen (or window.ctzn alias) to:
// 1) request wallet account
// 2) sign entry payload + envelope with personal_sign
// 3) submit to runtime
const submission = await client.submitWithBrowserWallet({
  namespace: "audit.procurement",
  action: "RECORD_EVENT",
  objectId: "procurement:event:42",
  payload: {
    event: "BID_OPENED",
    document_hash: "sha256:abcd"
  }
});

const receipt = await client.waitForReceipt(submission.receipt.receipt_id, {
  pollIntervalMs: 500,
  timeoutMs: 30_000
});
console.log(receipt);
```

## Off-chain attachment MIME allowlist (wallet + app prechecks)

For encrypted file intent/commit flows, the SDK exports a runtime-aligned MIME
allowlist constant so browser wallet flows and dApps can pre-validate
attachments before submit:

```ts
import { OFFCHAIN_ATTACHMENT_ALLOWED_MIME_TYPES } from "@citizen-protocol/typescript-sdk";

if (!OFFCHAIN_ATTACHMENT_ALLOWED_MIME_TYPES.includes(file.type)) {
  throw new Error(`Unsupported attachment type: ${file.type}`);
}
```

Current allowlist includes audio/video/docs/archives/spreadsheets/images:
- audio: `audio/mpeg`, `audio/mp3`, `audio/wav`, `audio/x-wav`, `audio/wave`,
  `audio/mp4`, `audio/ogg`
- video: `video/mp4`, `video/webm`, `video/quicktime`
- docs/sheets/archives: `application/pdf`, `application/zip`,
  `application/x-zip-compressed`, `application/msword`,
  `application/vnd.ms-word`,
  `application/vnd.openxmlformats-officedocument.wordprocessingml.document`,
  `application/vnd.ms-excel`, `application/msexcel`,
  `application/vnd.openxmlformats-officedocument.spreadsheetml.sheet`
- images: `image/jpeg`, `image/png`, `image/webp`


## Wallet-controlled form signing flow (builder app pattern)

For app-builder forms where sensitive user fields should stay in wallet-controlled flows, use the Citizen extension protocol-signing methods via the SDK helper:

```ts
import { signCitizenPayloadWithWallet } from "@citizen-protocol/typescript-sdk";

const signed = await signCitizenPayloadWithWallet({
  payload: {
    schema_version: "1.0.0",
    namespace: "identity.citizen",
    action: "SUBMIT_PROFILE",
    form_payload: formJson
  }
});

// Send signed envelope to builder backend
await fetch("/api/forms/submit", {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: JSON.stringify(signed)
});
```

To anchor an encrypted form host reference on-chain as a commitment receipt, use the SDK namespace helper:

```ts
import { createFormCommitmentReceipt } from "@citizen-protocol/typescript-sdk";

const tx = createFormCommitmentReceipt({
  formId: "form-001",
  dataHash: "sha256:7a0c4f...d2",
  encryptedFormUrl: "https://storage.example.gov/forms/form-001.cipher",
  commitmentReceipt: {
    hosted_at: new Date().toISOString(),
    storage_provider: "example.gov-encrypted-blob-store"
  }
});

// tx.namespace === "forms.commitment"
// tx.action === "SUBMIT_COMMITMENT_RECEIPT"
```

The helper calls `ctzn_getCitizenSigner` + `ctzn_signCitizenTx` and returns runtime-aligned commitment fields:
- `payloadHash` in `sha256:<hex>` format
- canonical `signingPayload`
- signer metadata + signature for backend verification and chain anchoring
- `signatureScope` indicating whether signature verification should use `payloadHash` (`payload_hash_v1`) or canonical payload (`canonical_payload_v1`)

For landing-page onboarding backends that enforce wallet-first submission, map these fields directly:
- `signer` -> `walletSignerDid`
- `verifyingKey` -> `walletVerifyingKey`
- `signature` -> `walletSignature`
- `payloadHash` -> `walletPayloadHash`
- `signingPayload` -> `walletSigningPayload`
- `signatureScope` -> `walletSignatureScope`
- `algorithm` -> `walletAlgorithm`

## Server-side signer flow (optional)

```ts
import { CitizenNodeClient, Ed25519Signer } from "@citizen-protocol/typescript-sdk";
import { readFileSync } from "node:fs";

const signer = new Ed25519Signer({
  signerId: "did:ledger:builder:alpha",
  privateKeyPem: readFileSync("./builder-ed25519.pem", "utf8")
});

const client = new CitizenNodeClient({ baseUrl: "http://127.0.0.1:8080" });
const submission = await client.submitTransaction({
  namespace: "audit.procurement",
  action: "RECORD_EVENT",
  objectId: "procurement:event:42",
  payload: { event: "BID_OPENED" },
  signer
});
```

`Ed25519Signer.sign` returns the signature as `ed25519:<hex>`: the signature scheme label followed by the hex-encoded Ed25519 signature bytes. Nodes accept this scheme-prefixed form as well as legacy bare-hex signatures.


## Hybrid signatures (`/pqsign` subpath)

`@citizen-protocol/typescript-sdk/pqsign` provides the composite Ed25519 plus ML-DSA-65 signatures from the protocol: `signHybrid`, `verifyHybrid`, `hybridKeyringFromSeeds`, and `hybridPublicKeys` (including `did:key:hybrid-ed25519-mldsa65` identifiers). The signed preimage binds the caller domain and the scheme label, the wire format is `hybrid-ed25519-mldsa65:<hex>`, and signatures interoperate with the Rust implementation in both directions. ML-DSA signing here uses the hedged FIPS 204 variant, so signatures are randomized; verification accepts hedged and deterministic signatures. The subpath is ESM-only and excluded from the CommonJS build.

## Cross-implementation hybrid wrap check

`npm run interop:pqkem` builds the SDK and then drives the Rust wallet interop binary in both directions: TypeScript wraps a DEK that Rust unwraps, and Rust wraps a DEK that TypeScript unwraps. It needs a Rust toolchain and runs in the `pqkem-interop` CI job.

## Live smoke script modes

The release-gate smoke script supports both externally managed nodes and self-started local runs.

From `sdk/typescript/`, run the default flow with:

```bash
npm run smoke:live
```

Equivalent direct invocations (from repo root) are:

```bash
# default: expect node already running at CITIZEN_NODE_URL
node sdk/typescript/scripts/live_node_smoke.mjs

# start a local blockchain node without Docker (cargo run)
CITIZEN_NODE_MODE=local \
CITIZEN_LOCAL_PROTOCOL_DIR=citizen-protocol \
CITIZEN_LOCAL_CONFIG_PATH=config/localnet/validator-alpha.toml \
node sdk/typescript/scripts/live_node_smoke.mjs

# start/stop through custom commands (for Docker or other runtimes)
CITIZEN_NODE_MODE=command \
CITIZEN_NODE_START_COMMAND="docker compose -f my-stack.yml up -d citizen-node" \
CITIZEN_NODE_STOP_COMMAND="docker compose -f my-stack.yml down" \
node sdk/typescript/scripts/live_node_smoke.mjs
```

Environment variables:
- `CITIZEN_NODE_URL` (default `http://127.0.0.1:8081`)
- `CITIZEN_NODE_MODE` (`external`, `local`, or `command`)
- `CITIZEN_LOCAL_PROTOCOL_DIR` (default `citizen-protocol`)
- `CITIZEN_LOCAL_CONFIG_PATH` (default `config/localnet/validator-alpha.toml`)
- `CITIZEN_NODE_START_COMMAND` / `CITIZEN_NODE_STOP_COMMAND` (for `command` mode)

## API

- `new CitizenNodeClient({ baseUrl, apiKey?, fetchImpl? })`
- `submitWithBrowserWallet({ namespace, action, objectId, payload?, walletProvider?, account?, requestMethod?, timestamp? })`
- `submitTransaction({ namespace, action, objectId, payload?, signer, timestamp? })`
- `submitEnvelope(envelope)`
- `getReceipt(receiptId)`
- `waitForReceipt(receiptId, { pollIntervalMs?, timeoutMs?, isTerminal? })`
- `signEntry(entry, signer)`
- `wrapEnvelope({ entry, signer, submittedAt? })`
- `createMultisigCreditGrant({ builderId, amount, multisigProofs })`
- `createSponsorshipUsage({ builderId, amount, creditGrantId, sponsorshipId, sponsoredDid })`
- `validateBuilderCreditsPayload({ action, payload })`
- `signCitizenPayloadWithWallet({ payload, provider? })`
- `OFFCHAIN_ATTACHMENT_ALLOWED_MIME_TYPES`

Signer options:

- `BrowserWalletSigner({ provider?, account?, requestMethod? })`
- `Ed25519Signer({ signerId, privateKeyPem })`

## Post-quantum DEK wrapping (`/pqkem` subpath)

`@citizen-protocol/typescript-sdk/pqkem` exposes the hybrid X25519 plus ML-KEM-768 DEK wrap shared with the wallet surfaces: `wrapDekHybrid`, `unwrapDekHybrid`, `deriveHybridWrapKey`, `generateReaderKeyring`, `readerKeyringFromSecrets`, and `readerKeyringPublicKeys`. The wire format is version 2, then a 24-byte XChaCha20-Poly1305 nonce, the ML-KEM ciphertext, and the sealed DEK, matching the Rust wallet byte for byte. `docs/test-vectors/pq/dek_wrap_hybrid.json` in the protocol repository holds the shared vectors.

The subpath is ESM-only because it depends on `@noble/post-quantum`, needs Node 20.19 or newer, and is excluded from the CommonJS build.

## JavaScript migration notes

The package remains compatible with JavaScript consumers. No runtime wrapper is required; use either ESM `import` or CJS `require` depending on your project:

```js
// ESM
import { CitizenNodeClient } from "@citizen-protocol/typescript-sdk";
```

```js
// CommonJS
const { CitizenNodeClient } = require("@citizen-protocol/typescript-sdk");
```

Runtime artifacts and generated type declarations are published together:
- ESM entrypoint: `dist/esm/index.js`
- CJS entrypoint: `dist/cjs/index.js`
- Types entrypoint: `dist/esm/index.d.ts`

## Supported Node and module patterns

- Minimum Node.js version: `>=18`
- Supported package entrypoints: `import`, `require`, and `types` via `exports`
- Browser usage is supported when a `window.citizen` or `window.ctzn` wallet provider is available

## Release rollout helpers

From `sdk/typescript/`:

```bash
npm run release:check
npm run release:pack
# publish prerelease for builder validation
npm run release:next
```

- `release:check` runs the stable quality gates (`typecheck`, `test`, `build`, `api:check`).
- `release:pack` validates publish contents with `npm pack --dry-run`.
- `release:next` publishes a prerelease package under the npm `next` tag.

Detailed bump/deprecation policy is documented in `docs/RELEASE_ROLLOUT_STRATEGY.md`.

## Public API drift guard

From `sdk/typescript/`:

```bash
npm run api:check
npm run api:report
```

- `api:check` verifies `docs/PUBLIC_API_SURFACE_BASELINE.md` matches current source exports.
- `api:report` regenerates the baseline file when intentional API changes are made.

## Example TypeScript app

A minimal compile-checked builder example lives at `examples/basic-client.ts`.

From `sdk/typescript/`:

```bash
npm run example:build
```

This validates the integration pattern and type contracts without requiring a running node.

## Notes

- Canonical JSON key ordering is applied before signatures are generated, keeping signatures deterministic across runtimes.
- Runtime write endpoints may require `x-api-key` depending on node operator policy (`api_auth_required`).
- Browser wallet signing expects the Citizen extension provider to expose `citizen_requestAccounts` and `personal_sign` (or a custom `requestMethod`).
- `builder.credits` helper builders provide first-class operation construction for `MULTISIG_CREDIT_GRANT` and `SPONSOR_USAGE`, including pre-submit payload validation for required fields.
