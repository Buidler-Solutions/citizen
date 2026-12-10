/**
 * Post-quantum ballot encryption (voter side).
 *
 * Hybrid KEM wrap: X25519 + ML-KEM-768, HKDF-SHA256, XChaCha20-Poly1305 (the
 * same audited construction the protocol uses for KYC confidentiality). An
 * adversary must break both the classical and the post-quantum KEM to
 * recover a ballot, so ballots recorded today resist harvest-now-decrypt-
 * later. The election admin console decrypts with the tally keyring it
 * generated when opening the election (election-admin/src/ballotCrypto.ts).
 */

import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { x25519 } from "@noble/curves/ed25519.js";

import { HYBRID_KEM_WRAP_ALGORITHM, HYBRID_KEM_WRAP_VERSION, wrapDekHybrid } from "./pqkem";

export const BALLOT_KEM_ALGORITHM = HYBRID_KEM_WRAP_ALGORITHM;
export const BALLOT_WRAP_VERSION = HYBRID_KEM_WRAP_VERSION;

const TEXT_ENCODER = new TextEncoder();
const XCHACHA_NONCE_BYTES = 24;
const DEK_BYTES = 32;

export interface ElectionTallyPublicKeys {
  x25519PublicKeyHex: string;
  mlkemPublicKeyHex: string;
}

export interface EncryptedBallot {
  enc_ballot: string;
  epk: string;
  wrapped_dek: string;
  wrap_context: string;
  reader_id: string;
  wrap_version: number;
  kem_algorithm: string;
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function randomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

function toBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

export function encryptBallot(
  selections: unknown,
  tallyKeys: ElectionTallyPublicKeys,
  electionId: string,
): EncryptedBallot {
  const readerId = `did:key:x25519:${tallyKeys.x25519PublicKeyHex}`;
  const wrapContext = `${electionId}:${readerId}`;

  const dek = randomBytes(DEK_BYTES);
  const ephemeralSecret = randomBytes(32);
  const ephemeralPublic = x25519.getPublicKey(ephemeralSecret);

  const wrappedDekHex = wrapDekHybrid({
    dek,
    authorX25519SecretKey: ephemeralSecret,
    readerX25519PublicKeyHex: tallyKeys.x25519PublicKeyHex,
    readerMlkemPublicKeyHex: tallyKeys.mlkemPublicKeyHex,
    wrapContext,
    readerDid: readerId,
  });

  const nonce = randomBytes(XCHACHA_NONCE_BYTES);
  const plaintext = TEXT_ENCODER.encode(JSON.stringify(selections));
  const ciphertext = xchacha20poly1305(dek, nonce).encrypt(plaintext);

  const encBallot = new Uint8Array(nonce.length + ciphertext.length);
  encBallot.set(nonce, 0);
  encBallot.set(ciphertext, nonce.length);

  return {
    enc_ballot: toBase64(encBallot),
    epk: toHex(ephemeralPublic),
    wrapped_dek: wrappedDekHex,
    wrap_context: wrapContext,
    reader_id: readerId,
    wrap_version: BALLOT_WRAP_VERSION,
    kem_algorithm: BALLOT_KEM_ALGORITHM,
  };
}
