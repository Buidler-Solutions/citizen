import { ed25519 } from "@noble/curves/ed25519.js";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";

export const HYBRID_SIGNATURE_SCHEME_LABEL = "hybrid-ed25519-mldsa65";
export const PREVOTE_SIGNING_DOMAIN = "citizen.prevote.v1";
export const COMMIT_PROOF_SIGNING_DOMAIN = "citizen.commit.v1";
export const ED25519_SEED_BYTES = 32;
export const MLDSA65_SEED_BYTES = 32;
export const ED25519_PUBLIC_KEY_BYTES = 32;
export const MLDSA65_PUBLIC_KEY_BYTES = 1952;
export const ED25519_SIGNATURE_BYTES = 64;
export const MLDSA65_SIGNATURE_BYTES = 3309;
export const HYBRID_PUBLIC_KEY_BYTES = ED25519_PUBLIC_KEY_BYTES + MLDSA65_PUBLIC_KEY_BYTES;
export const HYBRID_SIGNATURE_BYTES = ED25519_SIGNATURE_BYTES + MLDSA65_SIGNATURE_BYTES;

const TEXT_ENCODER = new TextEncoder();

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function fromHex(hex: string): Uint8Array {
  if (hex.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(hex)) {
    throw new Error("invalid hex string");
  }
  const bytes = new Uint8Array(hex.length / 2);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = parseInt(hex.slice(index * 2, index * 2 + 2), 16);
  }
  return bytes;
}

export interface HybridSigningKeyring {
  ed25519Seed: Uint8Array;
  ed25519PrivateKey: Uint8Array;
  ed25519PublicKey: Uint8Array;
  mldsaSeed: Uint8Array;
  mldsaSecretKey: Uint8Array;
  mldsaPublicKey: Uint8Array;
}

export interface HybridPublicKeys {
  ed25519PublicKeyHex: string;
  mldsaPublicKeyHex: string;
  publicKeyHex: string;
  did: string;
}

export function hybridKeyringFromSeeds({
  ed25519SeedHex,
  mldsaSeedHex
}: {
  ed25519SeedHex: string;
  mldsaSeedHex: string;
}): HybridSigningKeyring {
  const ed25519Seed = fromHex(ed25519SeedHex);
  if (ed25519Seed.length !== ED25519_SEED_BYTES) {
    throw new Error(`ed25519 seed must be ${ED25519_SEED_BYTES} bytes, got ${ed25519Seed.length}`);
  }
  const mldsaSeed = fromHex(mldsaSeedHex);
  if (mldsaSeed.length !== MLDSA65_SEED_BYTES) {
    throw new Error(`ML-DSA-65 seed must be ${MLDSA65_SEED_BYTES} bytes, got ${mldsaSeed.length}`);
  }
  const ed25519PublicKey = ed25519.getPublicKey(ed25519Seed);
  const mldsaKeypair = ml_dsa65.keygen(mldsaSeed);
  return {
    ed25519Seed,
    ed25519PrivateKey: ed25519Seed,
    ed25519PublicKey,
    mldsaSeed,
    mldsaSecretKey: mldsaKeypair.secretKey,
    mldsaPublicKey: mldsaKeypair.publicKey
  };
}

export function generateHybridKeyring(): HybridSigningKeyring {
  const ed25519Seed = new Uint8Array(32);
  const mldsaSeed = new Uint8Array(32);
  globalThis.crypto.getRandomValues(ed25519Seed);
  globalThis.crypto.getRandomValues(mldsaSeed);
  return hybridKeyringFromSeeds({
    ed25519SeedHex: toHex(ed25519Seed),
    mldsaSeedHex: toHex(mldsaSeed)
  });
}

export function hybridPublicKeys(keyring: HybridSigningKeyring): HybridPublicKeys {
  const publicKeyBytes = new Uint8Array(HYBRID_PUBLIC_KEY_BYTES);
  publicKeyBytes.set(keyring.ed25519PublicKey, 0);
  publicKeyBytes.set(keyring.mldsaPublicKey, ED25519_PUBLIC_KEY_BYTES);
  const publicKeyHex = toHex(publicKeyBytes);
  return {
    ed25519PublicKeyHex: toHex(keyring.ed25519PublicKey),
    mldsaPublicKeyHex: toHex(keyring.mldsaPublicKey),
    publicKeyHex,
    did: `did:key:${HYBRID_SIGNATURE_SCHEME_LABEL}:${publicKeyHex}`
  };
}

function canonicalJson(value: Record<string, string | number>): string {
  const keys = Object.keys(value).sort();
  return `{${keys.map((key) => `${JSON.stringify(key)}:${JSON.stringify(value[key])}`).join(",")}}`;
}

export function prevoteSigningMessage(
  height: number,
  blockHash: string,
  validatorId: string
): string {
  return canonicalJson({ block_hash: blockHash, height, validator_id: validatorId });
}

export function commitProofSigningMessage(height: number, blockHash: string): string {
  return canonicalJson({ block_hash: blockHash, height });
}

export function hybridSigningPreimage(domain: string, message: string | Uint8Array): Uint8Array {
  const messageBytes = typeof message === "string" ? TEXT_ENCODER.encode(message) : message;
  const domainBytes = TEXT_ENCODER.encode(domain);
  const labelBytes = TEXT_ENCODER.encode(HYBRID_SIGNATURE_SCHEME_LABEL);
  const preimage = new Uint8Array(domainBytes.length + labelBytes.length + messageBytes.length + 2);
  let offset = 0;
  preimage.set(domainBytes, offset);
  offset += domainBytes.length;
  preimage[offset] = 0;
  offset += 1;
  preimage.set(labelBytes, offset);
  offset += labelBytes.length;
  preimage[offset] = 0;
  offset += 1;
  preimage.set(messageBytes, offset);
  return preimage;
}

export function signHybrid({
  keyring,
  domain,
  message
}: {
  keyring: HybridSigningKeyring;
  domain: string;
  message: string | Uint8Array;
}): string {
  const preimage = hybridSigningPreimage(domain, message);
  const ed25519Signature = ed25519.sign(preimage, keyring.ed25519PrivateKey);
  const mldsaSignature = ml_dsa65.sign(preimage, keyring.mldsaSecretKey);
  const signatureBytes = new Uint8Array(HYBRID_SIGNATURE_BYTES);
  signatureBytes.set(ed25519Signature, 0);
  signatureBytes.set(mldsaSignature, ED25519_SIGNATURE_BYTES);
  return `${HYBRID_SIGNATURE_SCHEME_LABEL}:${toHex(signatureBytes)}`;
}

export function parseHybridSignature(signature: string): Uint8Array {
  const prefix = `${HYBRID_SIGNATURE_SCHEME_LABEL}:`;
  if (!signature.startsWith(prefix)) {
    throw new Error(`unsupported hybrid signature label: expected prefix ${prefix}`);
  }
  const bytes = fromHex(signature.slice(prefix.length));
  if (bytes.length !== HYBRID_SIGNATURE_BYTES) {
    throw new Error(
      `invalid hybrid signature length: expected ${HYBRID_SIGNATURE_BYTES} bytes, got ${bytes.length}`
    );
  }
  return bytes;
}

export function verifyHybrid({
  publicKeys,
  domain,
  message,
  signature
}: {
  publicKeys: HybridPublicKeys | { ed25519PublicKeyHex: string; mldsaPublicKeyHex: string };
  domain: string;
  message: string | Uint8Array;
  signature: string;
}): void {
  const bytes = parseHybridSignature(signature);
  const preimage = hybridSigningPreimage(domain, message);
  const ed25519Signature = bytes.slice(0, ED25519_SIGNATURE_BYTES);
  const mldsaSignature = bytes.slice(ED25519_SIGNATURE_BYTES);

  const ed25519PublicKey = fromHex(publicKeys.ed25519PublicKeyHex);
  if (ed25519PublicKey.length !== ED25519_PUBLIC_KEY_BYTES) {
    throw new Error(`ed25519 public key must be ${ED25519_PUBLIC_KEY_BYTES} bytes`);
  }
  if (!ed25519.verify(ed25519Signature, preimage, ed25519PublicKey)) {
    throw new Error("ed25519 component verification failed");
  }

  const mldsaPublicKey = fromHex(publicKeys.mldsaPublicKeyHex);
  if (mldsaPublicKey.length !== MLDSA65_PUBLIC_KEY_BYTES) {
    throw new Error(`ML-DSA-65 public key must be ${MLDSA65_PUBLIC_KEY_BYTES} bytes`);
  }
  if (!ml_dsa65.verify(mldsaSignature, preimage, mldsaPublicKey)) {
    throw new Error("ML-DSA-65 component verification failed");
  }
}
