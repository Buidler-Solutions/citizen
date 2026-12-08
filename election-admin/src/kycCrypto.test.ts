import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { chacha20poly1305, xchacha20poly1305 } from '@noble/ciphers/chacha.js';
import { x25519 } from '@noble/curves/ed25519.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { describe, expect, it } from 'vitest';

import { decryptKycHybrid } from './kycCrypto';

function toHex(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString('hex');
}

function fromHex(hex: string): Uint8Array {
  return new Uint8Array(Buffer.from(hex, 'hex'));
}

function loadVectors(): Array<Record<string, string>> {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const fixturePath = path.resolve(
    testDir,
    '../../citizen-protocol/docs/test-vectors/pq/dek_wrap_hybrid.json',
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8')).vectors;
}

function encryptPayload(dek: Uint8Array, nonceLength: 12 | 24) {
  const nonce = new Uint8Array(nonceLength).fill(0x2a);
  const plaintext = new TextEncoder().encode(
    JSON.stringify({ full_name: 'Katherine', address: '4 Apollo Rd' }),
  );
  const cipher =
    nonceLength === 24 ? xchacha20poly1305(dek, nonce) : chacha20poly1305(dek, nonce);
  return { nonce, ciphertext: cipher.encrypt(plaintext) };
}

describe('election-admin KYC decrypt interop', () => {
  it('decrypts every hybrid KEM wrap vector', async () => {
    for (const vector of loadVectors()) {
      const dek = fromHex(vector.dek_hex);
      const { nonce, ciphertext } = encryptPayload(dek, 24);
      const authorPublicKeyHex =
        vector.author_x25519_public_key_hex ??
        toHex(x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)));

      const decrypted = await decryptKycHybrid(
        toHex(ciphertext),
        toHex(nonce),
        authorPublicKeyHex,
        [{ reader_id: vector.reader_did, wrapped_dek: vector.expected_wrapped_dek_hex }],
        vector.reader_did,
        vector.reader_x25519_secret_hex,
        { mlkemSeedHex: vector.reader_mlkem_seed_hex, wrapContext: vector.wrap_context },
      );

      expect(decrypted).toEqual({ full_name: 'Katherine', address: '4 Apollo Rd' });
    }
  });

  it('decrypts Rust-style legacy XChaCha20-Poly1305 wraps and payloads', async () => {
    const authorSecret = new Uint8Array(32).fill(0x64);
    const adminSecret = new Uint8Array(32).fill(0x74);
    const authorPublicKey = x25519.getPublicKey(authorSecret);
    const adminPublicKey = x25519.getPublicKey(adminSecret);
    const dek = new Uint8Array(32).fill(0x0f);

    const wrapKey = sha256(x25519.getSharedSecret(authorSecret, adminPublicKey));
    const wrapNonce = new Uint8Array(24).fill(0x51);
    const wrapCiphertext = xchacha20poly1305(wrapKey, wrapNonce).encrypt(dek);
    const wrapped = new Uint8Array(24 + wrapCiphertext.length);
    wrapped.set(wrapNonce, 0);
    wrapped.set(wrapCiphertext, 24);

    const { nonce, ciphertext } = encryptPayload(dek, 24);

    const decrypted = await decryptKycHybrid(
      toHex(ciphertext),
      toHex(nonce),
      toHex(authorPublicKey),
      [{ reader_id: 'did:key:x25519:admin', wrapped_dek: toHex(wrapped) }],
      'did:key:x25519:admin',
      toHex(adminSecret),
    );

    expect(decrypted).toEqual({ full_name: 'Katherine', address: '4 Apollo Rd' });
  });

  it('keeps 12-byte legacy envelopes working', async () => {
    const authorSecret = new Uint8Array(32).fill(0x65);
    const adminSecret = new Uint8Array(32).fill(0x75);
    const authorPublicKey = x25519.getPublicKey(authorSecret);
    const adminPublicKey = x25519.getPublicKey(adminSecret);
    const dek = new Uint8Array(32).fill(0x1f);

    const wrapKey = sha256(x25519.getSharedSecret(authorSecret, adminPublicKey));
    const wrapNonce = new Uint8Array(12).fill(0x52);
    const wrapCiphertext = chacha20poly1305(wrapKey, wrapNonce).encrypt(dek);
    const wrapped = new Uint8Array(12 + wrapCiphertext.length);
    wrapped.set(wrapNonce, 0);
    wrapped.set(wrapCiphertext, 12);

    const { nonce, ciphertext } = encryptPayload(dek, 12);

    const decrypted = await decryptKycHybrid(
      toHex(ciphertext),
      toHex(nonce),
      toHex(authorPublicKey),
      [{ reader_id: 'did:key:x25519:admin', wrapped_dek: toHex(wrapped) }],
      'did:key:x25519:admin',
      toHex(adminSecret),
    );

    expect(decrypted).toEqual({ full_name: 'Katherine', address: '4 Apollo Rd' });
  });

  it('returns null when a hybrid wrap arrives without a keyring', async () => {
    const vector = loadVectors()[0];
    const dek = fromHex(vector.dek_hex);
    const { nonce, ciphertext } = encryptPayload(dek, 24);
    const authorPublicKeyHex =
      vector.author_x25519_public_key_hex ??
      toHex(x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)));

    const decrypted = await decryptKycHybrid(
      toHex(ciphertext),
      toHex(nonce),
      authorPublicKeyHex,
      [{ reader_id: vector.reader_did, wrapped_dek: vector.expected_wrapped_dek_hex }],
      vector.reader_did,
      vector.reader_x25519_secret_hex,
    );

    expect(decrypted).toBeNull();
  });
});
