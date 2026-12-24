/**
 * Ed25519 entry signing + runtime envelope construction.
 *
 * Standalone port of the Citizen ledger entry contract (canonical JSON,
 * Ed25519 hex keys, `did:key:ed25519:<hex>` DIDs) so this app signs
 * envelopes the node accepts without importing any other monorepo code.
 */

import {
  createPrivateKey,
  createPublicKey,
  randomUUID,
  sign as cryptoSign,
  verify as cryptoVerify,
} from "node:crypto";

const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
const ED25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");

export function publicKeyFromPrivateKeyHex(privateKeyHex: string): string {
  const privateKey = createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(privateKeyHex, "hex")]),
    format: "der",
    type: "pkcs8",
  });
  const publicKey = createPublicKey(privateKey);
  return Buffer.from(publicKey.export({ type: "spki", format: "der" }))
    .subarray(-32)
    .toString("hex");
}

export function didFromPublicKeyHex(publicKeyHex: string): string {
  return `did:key:ed25519:${publicKeyHex}`;
}

export function signMessage(message: string, privateKeyHex: string): string {
  const privateKey = createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(privateKeyHex, "hex")]),
    format: "der",
    type: "pkcs8",
  });
  return cryptoSign(null, Buffer.from(message, "utf8"), privateKey).toString("hex");
}

export function verifyMessage(
  message: string,
  signatureHex: string,
  publicKeyHex: string
): boolean {
  try {
    const publicKey = createPublicKey({
      key: Buffer.concat([ED25519_SPKI_PREFIX, Buffer.from(publicKeyHex, "hex")]),
      format: "der",
      type: "spki",
    });
    return cryptoVerify(
      null,
      Buffer.from(message, "utf8"),
      publicKey,
      Buffer.from(signatureHex, "hex")
    );
  } catch {
    return false;
  }
}

/**
 * Canonical JSON: object keys sorted recursively, compact separators —
 * mirrors `canonical_json` in the Citizen ledger so signatures verify on-chain.
 */
export function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map(canonicalJson).join(",")}]`;
  }
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj)
    .filter((key) => obj[key] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(obj[k])}`).join(",")}}`;
}

export interface LedgerEntryInput {
  namespace: string;
  action: string;
  object_id: string;
  payload: Record<string, unknown>;
  author: string;
  authorPublicKeyHex: string;
  timestamp?: number;
}

export interface SignedLedgerEntry {
  entry_id: string;
  namespace: string;
  action: string;
  object_id: string;
  payload: Record<string, unknown>;
  author: string;
  signature: string;
  timestamp: number;
  privacy_flag: boolean;
  privacy_mode: string;
}

export function buildSignedEntry(
  input: LedgerEntryInput,
  privateKeyHex: string
): SignedLedgerEntry {
  const timestamp = input.timestamp ?? Math.floor(Date.now() / 1000);
  const entryId = randomUUID();
  const signingPayload = {
    entry_id: entryId,
    namespace: input.namespace,
    action: input.action,
    object_id: input.object_id,
    payload: { ...input.payload, author_public_key: input.authorPublicKeyHex },
    author: input.author,
    timestamp,
  };
  const signature = signMessage(canonicalJson(signingPayload), privateKeyHex);
  return {
    ...signingPayload,
    payload: signingPayload.payload,
    signature,
    privacy_flag: false,
    privacy_mode: "none",
  };
}

export interface HybridPrivacyFields {
  privacy_flag: true;
  privacy_mode: "hybrid";
  payload_commitment: string;
  ciphertext_hex: string;
  nonce_hex: string;
  authorized_readers: string[];
  key_wrapped_secrets: Array<{ reader_id: string; wrapped_dek: string; wrap_algorithm: string }>;
  consent_receipt: {
    subject_did: string;
    data_hash: string;
    policy_ref: string;
    granted_at: number;
    expires_at: number;
    authorized_readers: string[];
    field_reader_acls: Record<string, never>;
  };
}

export interface RuntimeEnvelope {
  envelope_id: string;
  signer: string;
  signature: string;
  submitted_at: string;
  payload: Record<string, unknown>;
  signature_scope?: string;
  co_signatures?: unknown[];
}

/**
 * Build the runtime envelope exactly like the landing-page onboarding relay:
 * the Ed25519 signature covers the canonical entry (without privacy fields),
 * then the hybrid privacy fields are spread into the submitted payload.
 */
export function buildRuntimeEnvelope(params: {
  namespace: string;
  action: string;
  objectId: string;
  entryId: string;
  entryPayload: Record<string, unknown>;
  privacy: HybridPrivacyFields;
  author: string;
  authorPublicKeyHex: string;
  signingKeyHex: string;
}): RuntimeEnvelope {
  const timestamp = Math.floor(Date.now() / 1000);
  const entryId = params.entryId;
  const signingPayload = {
    entry_id: entryId,
    namespace: params.namespace,
    action: params.action,
    object_id: params.objectId,
    payload: { ...params.entryPayload, author_public_key: params.authorPublicKeyHex },
    author: params.author,
    timestamp,
  };
  const signature = signMessage(canonicalJson(signingPayload), params.signingKeyHex);
  return {
    envelope_id: randomUUID(),
    signer: params.author,
    signature,
    submitted_at: new Date().toISOString(),
    payload: {
      entry_id: entryId,
      namespace: params.namespace,
      action: params.action,
      object_id: params.objectId,
      payload: signingPayload.payload,
      ...params.privacy,
      author: params.author,
      signature,
      timestamp,
    },
  };
}

/** File-commit envelope shape used by the node's off-chain encrypted files API. */
export function buildFileCommitEnvelope(params: {
  namespace: string;
  objectId: string;
  payload: Record<string, unknown>;
  authorDid: string;
  signingKeyHex: string;
}): RuntimeEnvelope {
  const entry = buildSignedEntry(
    {
      namespace: params.namespace,
      action: "ENCRYPTED_FILE_COMMIT",
      object_id: params.objectId,
      payload: params.payload,
      author: params.authorDid,
      authorPublicKeyHex: publicKeyFromPrivateKeyHex(params.signingKeyHex),
    },
    params.signingKeyHex
  );
  return {
    envelope_id: randomUUID(),
    signer: entry.author,
    signature: entry.signature,
    signature_scope: "canonical_payload_v1",
    co_signatures: [],
    submitted_at: new Date().toISOString(),
    payload: entry as unknown as Record<string, unknown>,
  };
}

/** `certificate_submission:<hash-body>` object id, mirroring the landing page scheme. */
export function certificateObjectId(dataHash: string): string {
  const normalized = dataHash.trim().toLowerCase();
  const hashBody = normalized.startsWith("sha256:") ? normalized.slice("sha256:".length) : normalized;
  return `certificate_submission:${hashBody}`;
}
