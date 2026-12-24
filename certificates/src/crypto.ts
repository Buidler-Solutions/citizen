/**
 * Hybrid privacy crypto for certificate submissions — a byte-exact port of
 * the landing page onboarding relay scheme (see landing-page/backend/src/
 * lead/lead.service.ts) so both surfaces interoperate:
 *
 *   - payload DEK wrapped per authorized reader with X25519 ECDH
 *     (shared secret -> sha256 wrap key; deterministic nonce bound to the
 *     shared secret + DEK + wrap context) sealed with chacha20-poly1305
 *   - payload sealed with chacha20-poly1305 under the DEK
 *   - PDF attachment sealed separately with AES-256-GCM under its own
 *     content key, wrapped for the same readers via the identical scheme
 */

import {
  createCipheriv,
  createDecipheriv,
  createHash,
  createPrivateKey,
  createPublicKey,
  diffieHellman,
  generateKeyPairSync,
  randomBytes,
  type KeyObject,
} from "node:crypto";

export const X25519_SPKI_DER_PREFIX_HEX = "302a300506032b656e032100";
export const X25519_PKCS8_DER_PREFIX_HEX = "302e020100300506032b656e04220420";

export function normalizeX25519PublicKeyHex(value: string): string | null {
  const hex = value.trim().replace(/^0x/i, "").toLowerCase();
  return /^[a-f0-9]{64}$/.test(hex) ? hex : null;
}

export function x25519PrivateKeyFromHex(hex: string): KeyObject {
  const normalized = hex.trim().replace(/^0x/i, "").toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(normalized)) {
    throw new Error("X25519 private key must be 32-byte hex");
  }
  return createPrivateKey({
    key: Buffer.concat([Buffer.from(X25519_PKCS8_DER_PREFIX_HEX, "hex"), Buffer.from(normalized, "hex")]),
    format: "der",
    type: "pkcs8",
  });
}

export function x25519PublicKeyFromHex(hex: string): KeyObject {
  const normalized = normalizeX25519PublicKeyHex(hex);
  if (!normalized) throw new Error("X25519 public key must be 32-byte hex");
  return createPublicKey({
    key: Buffer.concat([Buffer.from(X25519_SPKI_DER_PREFIX_HEX, "hex"), Buffer.from(normalized, "hex")]),
    format: "der",
    type: "spki",
  });
}

export function exportX25519PublicKeyHex(privateKey: KeyObject): string {
  const der = createPublicKey(privateKey).export({ format: "der", type: "spki" }) as Buffer;
  return der.subarray(Buffer.from(X25519_SPKI_DER_PREFIX_HEX, "hex").length).toString("hex");
}

export interface AuthorX25519KeyPair {
  privateKey: KeyObject;
  publicKeyHex: string;
}

export function resolveAuthorX25519KeyPair(configuredHex?: string): AuthorX25519KeyPair {
  if (configuredHex) {
    try {
      const privateKey = x25519PrivateKeyFromHex(configuredHex);
      return { privateKey, publicKeyHex: exportX25519PublicKeyHex(privateKey) };
    } catch {
      // fall through to ephemeral
    }
  }
  const { privateKey } = generateKeyPairSync("x25519");
  return { privateKey, publicKeyHex: exportX25519PublicKeyHex(privateKey) };
}

/** Deterministic-context DEK wrap — identical to the landing page relay. */
export function wrapDekForReader(params: {
  dek: Buffer;
  authorPrivateKey: KeyObject;
  readerPublicKeyHex: string;
  wrapContext: string;
}): string {
  const sharedSecret = diffieHellman({
    privateKey: params.authorPrivateKey,
    publicKey: x25519PublicKeyFromHex(params.readerPublicKeyHex),
  });
  const wrapKey = createHash("sha256").update(sharedSecret).digest();
  const nonceInput = Buffer.concat([
    sharedSecret,
    params.dek,
    Buffer.from(params.wrapContext, "utf8"),
  ]);
  const nonce = createHash("sha256").update(nonceInput).digest().subarray(0, 12);
  const cipher = createCipheriv("chacha20-poly1305", wrapKey, nonce, { authTagLength: 16 });
  const wrapped = Buffer.concat([cipher.update(params.dek), cipher.final(), cipher.getAuthTag()]);
  return Buffer.concat([nonce, wrapped]).toString("hex");
}

/** Inverse of wrapDekForReader; throws if the AEAD tag does not verify. */
export function unwrapDekForReader(params: {
  wrappedHex: string;
  readerPrivateKey: KeyObject;
  authorPublicKeyHex: string;
  wrapContext: string;
}): Buffer {
  const blob = Buffer.from(params.wrappedHex, "hex");
  if (blob.length < 12 + 16 + 32) throw new Error("wrapped DEK blob too short");
  const nonce = blob.subarray(0, 12);
  const sealed = blob.subarray(12);
  const sharedSecret = diffieHellman({
    privateKey: params.readerPrivateKey,
    publicKey: x25519PublicKeyFromHex(params.authorPublicKeyHex),
  });
  const wrapKey = createHash("sha256").update(sharedSecret).digest();
  const decipher = createDecipheriv("chacha20-poly1305", wrapKey, nonce, { authTagLength: 16 });
  const tag = sealed.subarray(sealed.length - 16);
  const ciphertext = sealed.subarray(0, sealed.length - 16);
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]);
}

/**
 * Author-side unwrap: ECDH(author private, reader public) equals the same
 * shared secret used at wrap time (ECDH(author private, reader public)), so
 * the sealing author can open any per-reader wrap it created.
 */
export function unwrapDekAsAuthor(params: {
  wrappedHex: string;
  authorPrivateKey: KeyObject;
  readerPublicKeyHex: string;
}): Buffer {
  const blob = Buffer.from(params.wrappedHex, "hex");
  if (blob.length < 12 + 16 + 32) throw new Error("wrapped DEK blob too short");
  const nonce = blob.subarray(0, 12);
  const sealed = blob.subarray(12);
  const sharedSecret = diffieHellman({
    privateKey: params.authorPrivateKey,
    publicKey: x25519PublicKeyFromHex(params.readerPublicKeyHex),
  });
  const wrapKey = createHash("sha256").update(sharedSecret).digest();
  const decipher = createDecipheriv("chacha20-poly1305", wrapKey, nonce, { authTagLength: 16 });
  const tag = sealed.subarray(sealed.length - 16);
  const ciphertext = sealed.subarray(0, sealed.length - 16);
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]);
}

/** Seal the canonical form-fields JSON under a fresh DEK (chacha20-poly1305). */
export function sealFields(
  plaintext: string
): { dek: Buffer; nonce: Buffer; ciphertext: Buffer } {
  const dek = randomBytes(32);
  const nonce = randomBytes(12);
  const cipher = createCipheriv("chacha20-poly1305", dek, nonce, { authTagLength: 16 });
  const ciphertext = Buffer.concat([
    cipher.update(Buffer.from(plaintext, "utf8")),
    cipher.final(),
    cipher.getAuthTag(),
  ]);
  return { dek, nonce, ciphertext };
}

export function openFields(dek: Buffer, nonce: Buffer, ciphertext: Buffer): string {
  const tag = ciphertext.subarray(ciphertext.length - 16);
  const body = ciphertext.subarray(0, ciphertext.length - 16);
  const decipher = createDecipheriv("chacha20-poly1305", dek, nonce, { authTagLength: 16 });
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(body), decipher.final()]).toString("utf8");
}

/** Seal the PDF bytes with AES-256-GCM under a fresh content key. */
export function sealPdf(
  bytes: Buffer
): { key: Buffer; iv: Buffer; ciphertext: Buffer } {
  const key = randomBytes(32);
  const iv = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", key, iv);
  const ciphertext = Buffer.concat([
    cipher.update(bytes),
    cipher.final(),
    cipher.getAuthTag(),
  ]);
  return { key, iv, ciphertext };
}

export function openPdf(key: Buffer, iv: Buffer, ciphertext: Buffer): Buffer {
  const tag = ciphertext.subarray(ciphertext.length - 16);
  const body = ciphertext.subarray(0, ciphertext.length - 16);
  const decipher = createDecipheriv("aes-256-gcm", key, iv);
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(body), decipher.final()]);
}

export function sha256Hex(input: string | Buffer): string {
  return createHash("sha256").update(input).digest("hex");
}
