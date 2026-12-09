import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { x25519 } from "@noble/curves/ed25519.js";

import { chacha20Poly1305Decrypt } from "./chacha20poly1305";
import { readerKeyringFromSecrets, unwrapDekHybrid } from "./pqkem";

const TEXT_ENCODER = new TextEncoder();

const DEK_BYTES = 32;
const X25519_SECRET_BYTES = 32;
const MLKEM768_SEED_BYTES = 64;
const XCHACHA_NONCE_BYTES = 24;
const CHACHA_NONCE_BYTES = 12;
const POLY1305_TAG_BYTES = 16;
const MLKEM768_CIPHERTEXT_BYTES = 1088;

const LEGACY_CHACHA_WRAP_BYTES = CHACHA_NONCE_BYTES + DEK_BYTES + POLY1305_TAG_BYTES;
const LEGACY_XCHACHA_WRAP_BYTES = XCHACHA_NONCE_BYTES + DEK_BYTES + POLY1305_TAG_BYTES;
const HYBRID_WRAP_BYTES =
  1 + XCHACHA_NONCE_BYTES + MLKEM768_CIPHERTEXT_BYTES + DEK_BYTES + POLY1305_TAG_BYTES;

export const READER_MLKEM_SEED_INFO = "citizen.browser.reader.mlkem.v1";

export type OwnedTransactionWrapKind =
  | "hybrid-x25519-mlkem768"
  | "legacy-x25519-xchacha"
  | "legacy-x25519-chacha"
  | "unsupported";

export function ownedTransactionWrapKind(wrappedDekHex: string): OwnedTransactionWrapKind {
  const trimmed = wrappedDekHex.trim();
  if (!/^[0-9a-fA-F]*$/.test(trimmed) || trimmed.length % 2 !== 0) {
    return "unsupported";
  }
  const length = trimmed.length / 2;
  if (length === HYBRID_WRAP_BYTES) return "hybrid-x25519-mlkem768";
  if (length === LEGACY_XCHACHA_WRAP_BYTES) return "legacy-x25519-xchacha";
  if (length === LEGACY_CHACHA_WRAP_BYTES) return "legacy-x25519-chacha";
  return "unsupported";
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function fromHex(hex: string): Uint8Array {
  const trimmed = hex.trim();
  if (trimmed.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(trimmed)) {
    throw new Error("invalid hex string");
  }
  const bytes = new Uint8Array(trimmed.length / 2);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = parseInt(trimmed.slice(index * 2, index * 2 + 2), 16);
  }
  return bytes;
}

/**
 * Deterministic ML-KEM-768 reader seed for a wallet secret, so the hybrid
 * reader identity is recoverable from the same material as the X25519 half.
 */
export function deriveReaderMlkemSeed(walletSecret: Uint8Array): Uint8Array {
  if (walletSecret.length !== X25519_SECRET_BYTES) {
    throw new Error(
      `wallet secret must be ${X25519_SECRET_BYTES} bytes to derive a reader ML-KEM seed, got ${walletSecret.length}`
    );
  }
  return hkdf(
    sha256,
    walletSecret,
    undefined,
    TEXT_ENCODER.encode(READER_MLKEM_SEED_INFO),
    MLKEM768_SEED_BYTES
  );
}

export function unwrapOwnedTransactionDek({
  wrappedDekHex,
  readerX25519SecretKey,
  authorX25519PublicKeyHex,
  wrapContext,
  readerDid,
  readerMlkemSeedHex
}: {
  wrappedDekHex: string;
  readerX25519SecretKey: Uint8Array;
  authorX25519PublicKeyHex: string;
  wrapContext: string;
  readerDid: string;
  readerMlkemSeedHex?: string;
}): Uint8Array {
  if (readerX25519SecretKey.length !== X25519_SECRET_BYTES) {
    throw new Error(
      `reader X25519 secret key must be ${X25519_SECRET_BYTES} bytes, got ${readerX25519SecretKey.length}`
    );
  }
  const wrapped = fromHex(wrappedDekHex);
  const authorPublicKey = fromHex(authorX25519PublicKeyHex);
  if (authorPublicKey.length !== X25519_SECRET_BYTES) {
    throw new Error(`author X25519 public key must be ${X25519_SECRET_BYTES} bytes`);
  }

  if (wrapped.length === HYBRID_WRAP_BYTES) {
    if (!wrapContext || !readerDid) {
      throw new Error(
        "hybrid wrapped DEK requires wrapContext (entry_id:reader_id) and readerDid"
      );
    }
    const seedHex = readerMlkemSeedHex?.trim() || toHex(deriveReaderMlkemSeed(readerX25519SecretKey));
    const keyring = readerKeyringFromSecrets({
      x25519SecretKeyHex: toHex(readerX25519SecretKey),
      mlkemSeedHex: seedHex
    });
    return unwrapDekHybrid({
      wrappedDekHex: wrappedDekHex.trim(),
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorX25519PublicKeyHex.trim(),
      wrapContext,
      readerDid
    });
  }

  const sharedSecret = x25519.getSharedSecret(readerX25519SecretKey, authorPublicKey);
  const wrapKey = sha256(sharedSecret);

  if (wrapped.length === LEGACY_XCHACHA_WRAP_BYTES) {
    const nonce = wrapped.slice(0, XCHACHA_NONCE_BYTES);
    const ciphertext = wrapped.slice(XCHACHA_NONCE_BYTES);
    const dek = xchacha20poly1305(wrapKey, nonce).decrypt(ciphertext);
    if (dek.length !== DEK_BYTES) {
      throw new Error(`legacy XChaCha wrapped DEK must be ${DEK_BYTES} bytes, got ${dek.length}`);
    }
    return dek;
  }

  if (wrapped.length === LEGACY_CHACHA_WRAP_BYTES) {
    const nonce = wrapped.slice(0, CHACHA_NONCE_BYTES);
    const ciphertext = wrapped.slice(CHACHA_NONCE_BYTES);
    const dek = chacha20Poly1305Decrypt(wrapKey, nonce, ciphertext);
    if (!dek) {
      throw new Error("legacy ChaCha20-Poly1305 wrapped DEK unwrap failed");
    }
    if (dek.length !== DEK_BYTES) {
      throw new Error(`legacy ChaCha wrapped DEK must be ${DEK_BYTES} bytes, got ${dek.length}`);
    }
    return dek;
  }

  throw new Error(
    `unsupported wrapped DEK length: ${wrapped.length} bytes ` +
      `(expected ${HYBRID_WRAP_BYTES} hybrid, ${LEGACY_XCHACHA_WRAP_BYTES} legacy XChaCha, ` +
      `or ${LEGACY_CHACHA_WRAP_BYTES} legacy ChaCha)`
  );
}

export function decryptOwnedTransactionPayload({
  dek,
  nonceHex,
  ciphertextHex
}: {
  dek: Uint8Array;
  nonceHex: string;
  ciphertextHex: string;
}): Uint8Array {
  const nonce = fromHex(nonceHex);
  const ciphertext = fromHex(ciphertextHex);
  if (nonce.length === CHACHA_NONCE_BYTES) {
    const plaintext = chacha20Poly1305Decrypt(dek, nonce, ciphertext);
    if (!plaintext) {
      throw new Error("payload decryption failed (invalid key, nonce, or tag)");
    }
    return plaintext;
  }
  if (nonce.length === XCHACHA_NONCE_BYTES) {
    try {
      return xchacha20poly1305(dek, nonce).decrypt(ciphertext);
    } catch {
      throw new Error("payload decryption failed (invalid key, nonce, or tag)");
    }
  }
  throw new Error(`payload nonce must be 12 or 24 bytes, got ${nonce.length}`);
}
