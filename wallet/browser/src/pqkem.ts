import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { x25519 } from "@noble/curves/ed25519.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { ml_kem768 } from "@noble/post-quantum/ml-kem.js";

export const HYBRID_KEM_WRAP_ALGORITHM = "x25519-mlkem768-hkdfsha256-xchacha20poly1305";
export const HYBRID_KEM_WRAP_VERSION = 2;
export const MLKEM768_SEED_BYTES = 64;
export const MLKEM768_PUBLIC_KEY_BYTES = 1184;
export const MLKEM768_CIPHERTEXT_BYTES = 1088;

const HYBRID_WRAP_INFO_PREFIX = "citizen.pq.wrap.v1";
const XCHACHA_NONCE_BYTES = 24;
const XCHACHA_TAG_BYTES = 16;
const DEK_BYTES = 32;
const WRAP_KEY_BYTES = 32;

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

function randomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

export interface HybridReaderKeyring {
  x25519SecretKey: Uint8Array;
  x25519PublicKey: Uint8Array;
  mlkemSeed: Uint8Array;
  mlkemSecretKey: Uint8Array;
  mlkemPublicKey: Uint8Array;
}

export function readerKeyringFromSecrets({
  x25519SecretKeyHex,
  mlkemSeedHex
}: {
  x25519SecretKeyHex: string;
  mlkemSeedHex: string;
}): HybridReaderKeyring {
  const x25519SecretKey = fromHex(x25519SecretKeyHex);
  if (x25519SecretKey.length !== 32) {
    throw new Error(`x25519 secret key must be 32 bytes, got ${x25519SecretKey.length}`);
  }
  const mlkemSeed = fromHex(mlkemSeedHex);
  if (mlkemSeed.length !== MLKEM768_SEED_BYTES) {
    throw new Error(`ML-KEM seed must be ${MLKEM768_SEED_BYTES} bytes, got ${mlkemSeed.length}`);
  }
  const mlkemKeys = ml_kem768.keygen(mlkemSeed);
  return {
    x25519SecretKey,
    x25519PublicKey: x25519.getPublicKey(x25519SecretKey),
    mlkemSeed,
    mlkemSecretKey: mlkemKeys.secretKey,
    mlkemPublicKey: mlkemKeys.publicKey
  };
}

export function generateReaderKeyring(): HybridReaderKeyring {
  return readerKeyringFromSecrets({
    x25519SecretKeyHex: toHex(randomBytes(32)),
    mlkemSeedHex: toHex(randomBytes(MLKEM768_SEED_BYTES))
  });
}

export function readerKeyringPublicKeys(keyring: HybridReaderKeyring): {
  x25519PublicKeyHex: string;
  mlkemPublicKeyHex: string;
  mlkemPrivateKeyHex: string;
} {
  return {
    x25519PublicKeyHex: toHex(keyring.x25519PublicKey),
    mlkemPublicKeyHex: toHex(keyring.mlkemPublicKey),
    mlkemPrivateKeyHex: toHex(keyring.mlkemSeed)
  };
}

export function readerDidForKeyring(keyring: HybridReaderKeyring): string {
  return `did:key:x25519:${toHex(keyring.x25519PublicKey)}`;
}

export function deriveHybridWrapKey({
  sharedX25519,
  sharedMlkem,
  mlkemCiphertext,
  wrapContext,
  readerDid
}: {
  sharedX25519: Uint8Array;
  sharedMlkem: Uint8Array;
  mlkemCiphertext: Uint8Array;
  wrapContext: string;
  readerDid: string;
}): Uint8Array {
  if (sharedX25519.length !== 32) {
    throw new Error(`x25519 shared secret must be 32 bytes, got ${sharedX25519.length}`);
  }
  if (sharedMlkem.length !== 32) {
    throw new Error(`ML-KEM shared secret must be 32 bytes, got ${sharedMlkem.length}`);
  }
  const ikm = new Uint8Array(sharedX25519.length + sharedMlkem.length + mlkemCiphertext.length);
  ikm.set(sharedX25519, 0);
  ikm.set(sharedMlkem, sharedX25519.length);
  ikm.set(mlkemCiphertext, sharedX25519.length + sharedMlkem.length);

  const contextBytes = TEXT_ENCODER.encode(wrapContext);
  const readerBytes = TEXT_ENCODER.encode(readerDid);
  const prefixBytes = TEXT_ENCODER.encode(HYBRID_WRAP_INFO_PREFIX);
  const info = new Uint8Array(prefixBytes.length + contextBytes.length + readerBytes.length + 2);
  let offset = 0;
  info.set(prefixBytes, offset);
  offset += prefixBytes.length;
  info[offset] = 0;
  offset += 1;
  info.set(contextBytes, offset);
  offset += contextBytes.length;
  info[offset] = 0;
  offset += 1;
  info.set(readerBytes, offset);

  return hkdf(sha256, ikm, undefined, info, WRAP_KEY_BYTES);
}

export function wrapDekHybrid({
  dek,
  authorX25519SecretKey,
  readerX25519PublicKeyHex,
  readerMlkemPublicKeyHex,
  wrapContext,
  readerDid
}: {
  dek: Uint8Array;
  authorX25519SecretKey: Uint8Array;
  readerX25519PublicKeyHex: string;
  readerMlkemPublicKeyHex: string;
  wrapContext: string;
  readerDid: string;
}): string {
  const readerX25519PublicKey = fromHex(readerX25519PublicKeyHex);
  const readerMlkemPublicKey = fromHex(readerMlkemPublicKeyHex);
  if (readerMlkemPublicKey.length !== MLKEM768_PUBLIC_KEY_BYTES) {
    throw new Error(
      `ML-KEM public key must be ${MLKEM768_PUBLIC_KEY_BYTES} bytes, got ${readerMlkemPublicKey.length}`
    );
  }

  const sharedX25519 = x25519.getSharedSecret(authorX25519SecretKey, readerX25519PublicKey);
  const encapsulated = ml_kem768.encapsulate(readerMlkemPublicKey);
  if (encapsulated.cipherText.length !== MLKEM768_CIPHERTEXT_BYTES) {
    throw new Error(
      `unexpected ML-KEM ciphertext length: ${encapsulated.cipherText.length}`
    );
  }

  const wrapKey = deriveHybridWrapKey({
    sharedX25519,
    sharedMlkem: encapsulated.sharedSecret,
    mlkemCiphertext: encapsulated.cipherText,
    wrapContext,
    readerDid
  });
  const nonce = randomBytes(XCHACHA_NONCE_BYTES);
  const ciphertext = xchacha20poly1305(wrapKey, nonce).encrypt(dek);

  const wire = new Uint8Array(
    1 + XCHACHA_NONCE_BYTES + encapsulated.cipherText.length + ciphertext.length
  );
  wire[0] = HYBRID_KEM_WRAP_VERSION;
  wire.set(nonce, 1);
  wire.set(encapsulated.cipherText, 1 + XCHACHA_NONCE_BYTES);
  wire.set(ciphertext, 1 + XCHACHA_NONCE_BYTES + encapsulated.cipherText.length);
  return toHex(wire);
}

export function unwrapDekHybrid({
  wrappedDekHex,
  readerKeyring,
  authorX25519PublicKeyHex,
  wrapContext,
  readerDid
}: {
  wrappedDekHex: string;
  readerKeyring: HybridReaderKeyring;
  authorX25519PublicKeyHex: string;
  wrapContext: string;
  readerDid: string;
}): Uint8Array {
  const wire = fromHex(wrappedDekHex);
  const minimumLength = 1 + XCHACHA_NONCE_BYTES + MLKEM768_CIPHERTEXT_BYTES + XCHACHA_TAG_BYTES;
  if (wire.length < minimumLength) {
    throw new Error(
      `hybrid wrapped DEK is too short: expected at least ${minimumLength} bytes, got ${wire.length}`
    );
  }
  if (wire[0] !== HYBRID_KEM_WRAP_VERSION) {
    throw new Error(`unsupported hybrid wrapped DEK version: ${wire[0]}`);
  }

  const nonce = wire.slice(1, 1 + XCHACHA_NONCE_BYTES);
  const ciphertextStart = 1 + XCHACHA_NONCE_BYTES;
  const ciphertextEnd = ciphertextStart + MLKEM768_CIPHERTEXT_BYTES;
  const mlkemCiphertext = wire.slice(ciphertextStart, ciphertextEnd);
  const ciphertext = wire.slice(ciphertextEnd);

  const authorX25519PublicKey = fromHex(authorX25519PublicKeyHex);
  const sharedX25519 = x25519.getSharedSecret(readerKeyring.x25519SecretKey, authorX25519PublicKey);
  const sharedMlkem = ml_kem768.decapsulate(mlkemCiphertext, readerKeyring.mlkemSecretKey);

  const wrapKey = deriveHybridWrapKey({
    sharedX25519,
    sharedMlkem,
    mlkemCiphertext,
    wrapContext,
    readerDid
  });
  const dek = xchacha20poly1305(wrapKey, nonce).decrypt(ciphertext);
  if (dek.length !== DEK_BYTES) {
    throw new Error(`invalid DEK length after hybrid unwrap: expected ${DEK_BYTES} bytes, got ${dek.length}`);
  }
  return dek;
}
