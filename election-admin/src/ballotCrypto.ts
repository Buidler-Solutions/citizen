/**
 * Post-quantum ballot encryption for civic elections.
 *
 * Hybrid KEM wrap: X25519 + ML-KEM-768, HKDF-SHA256, XChaCha20-Poly1305 (the
 * same audited construction the protocol uses for KYC confidentiality). An
 * adversary must break both the classical and the post-quantum KEM to
 * recover a ballot, so ballots recorded today resist harvest-now-decrypt-
 * later.
 *
 * Flow:
 * 1. Election admin generates a tally keyring (X25519 secret + ML-KEM-768
 *    seed); both public keys are published in the OPEN_ELECTION payload.
 * 2. Voter generates an ephemeral X25519 keypair and a random DEK, wraps
 *    the DEK for the tally keyring, and encrypts the ballot selections
 *    with the DEK (see civic-voting/src/ballotCrypto.ts).
 * 3. Admin decrypts each ballot locally with the tally keyring.
 */

import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";

import {
  HYBRID_KEM_WRAP_ALGORITHM,
  HYBRID_KEM_WRAP_VERSION,
  readerKeyringFromSecrets,
  unwrapDekHybrid,
} from "./pqkem";

export const BALLOT_KEM_ALGORITHM = HYBRID_KEM_WRAP_ALGORITHM;
export const BALLOT_WRAP_VERSION = HYBRID_KEM_WRAP_VERSION;

const TEXT_DECODER = new TextDecoder();
const XCHACHA_NONCE_BYTES = 24;
const XCHACHA_TAG_BYTES = 16;
const DEK_BYTES = 32;

export interface ElectionTallyKeyPair {
  x25519PublicKeyHex: string;
  mlkemPublicKeyHex: string;
  x25519SecretKeyHex: string;
  mlkemSeedHex: string;
}

export interface ElectionTallySecrets {
  x25519SecretKeyHex: string;
  mlkemSeedHex: string;
}

export interface EncryptedBallotRecord {
  enc_ballot: string;
  epk: string;
  wrapped_dek: string;
  wrap_context: string;
  reader_id: string;
  wrap_version: number;
  kem_algorithm: string;
}

function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

function fromBase64(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function randomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

export function generateElectionKeyPair(): ElectionTallyKeyPair {
  const x25519SecretKey = randomBytes(32);
  const mlkemSeed = randomBytes(64);
  const keyring = readerKeyringFromSecrets({
    x25519SecretKeyHex: toHex(x25519SecretKey),
    mlkemSeedHex: toHex(mlkemSeed),
  });
  return {
    x25519PublicKeyHex: toHex(keyring.x25519PublicKey),
    mlkemPublicKeyHex: toHex(keyring.mlkemPublicKey),
    x25519SecretKeyHex: toHex(x25519SecretKey),
    mlkemSeedHex: toHex(mlkemSeed),
  };
}

export function tallyReaderId(x25519PublicKeyHex: string): string {
  return `did:key:x25519:${x25519PublicKeyHex}`;
}

export function decryptBallot(
  ballot: EncryptedBallotRecord,
  secrets: ElectionTallySecrets,
): unknown {
  if (ballot.kem_algorithm !== BALLOT_KEM_ALGORITHM) {
    throw new Error(`unsupported ballot KEM algorithm '${ballot.kem_algorithm}'`);
  }
  if (ballot.wrap_version !== BALLOT_WRAP_VERSION) {
    throw new Error(`unsupported ballot wrap version ${ballot.wrap_version}`);
  }

  const keyring = readerKeyringFromSecrets(secrets);
  const dek = unwrapDekHybrid({
    wrappedDekHex: ballot.wrapped_dek,
    readerKeyring: keyring,
    authorX25519PublicKeyHex: ballot.epk,
    wrapContext: ballot.wrap_context,
    readerDid: ballot.reader_id,
  });
  if (dek.length !== DEK_BYTES) {
    throw new Error(`invalid DEK length: expected ${DEK_BYTES} bytes, got ${dek.length}`);
  }

  const wire = fromBase64(ballot.enc_ballot);
  if (wire.length < XCHACHA_NONCE_BYTES + XCHACHA_TAG_BYTES + 1) {
    throw new Error(`ballot ciphertext too short: ${wire.length} bytes`);
  }
  const nonce = wire.slice(0, XCHACHA_NONCE_BYTES);
  const ciphertext = wire.slice(XCHACHA_NONCE_BYTES);
  const plaintext = xchacha20poly1305(dek, nonce).decrypt(ciphertext);
  return JSON.parse(TEXT_DECODER.decode(plaintext));
}
