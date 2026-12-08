import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { xchacha20poly1305 } from '@noble/ciphers/chacha.js';
import { x25519 } from '@noble/curves/ed25519.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { describe, expect, it } from 'vitest';

import { decryptKycAsHolderHybrid, encryptKycDataHybrid } from './kycCrypto';
import {
  generateReaderKeyring,
  readerKeyringFromSecrets,
  readerKeyringPublicKeys,
} from './pqkem';

function toHex(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString('hex');
}

function fromHex(hex: string): Uint8Array {
  return new Uint8Array(Buffer.from(hex, 'hex'));
}

function resolveVectorPath(): string {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  return path.resolve(
    testDir,
    '../../../citizen-protocol/docs/test-vectors/pq/dek_wrap_hybrid.json',
  );
}

function loadVectors(): Array<Record<string, string>> {
  return JSON.parse(readFileSync(resolveVectorPath(), 'utf8')).vectors;
}

function rustLegacyXChaChaWrap({
  dek,
  authorSecret,
  readerPublicKey,
}: {
  dek: Uint8Array;
  authorSecret: Uint8Array;
  readerPublicKey: Uint8Array;
}): string {
  const shared = x25519.getSharedSecret(authorSecret, readerPublicKey);
  const wrapKey = sha256(shared);
  const nonce = new Uint8Array(24).fill(0x42);
  const ciphertext = xchacha20poly1305(wrapKey, nonce).encrypt(dek);
  const wire = new Uint8Array(24 + ciphertext.length);
  wire.set(nonce, 0);
  wire.set(ciphertext, 24);
  return toHex(wire);
}

describe('kycCrypto hybrid and XChaCha interop', () => {
  it('decrypts Rust-style legacy XChaCha20-Poly1305 DEK wraps', async () => {
    const authorSecret = new Uint8Array(32).fill(0x61);
    const readerSecret = new Uint8Array(32).fill(0x71);
    const authorPublicKey = x25519.getPublicKey(authorSecret);
    const readerPublicKey = x25519.getPublicKey(readerSecret);
    const dek = new Uint8Array(32).fill(0x33);

    const wrappedDek = rustLegacyXChaChaWrap({ dek, authorSecret, readerPublicKey });
    const nonce = new Uint8Array(24).fill(0x17);
    const plaintext = new TextEncoder().encode(JSON.stringify({ full_name: 'Ada', address: '1 Main' }));
    const ciphertext = xchacha20poly1305(dek, nonce).encrypt(plaintext);

    const decrypted = await decryptKycAsHolderHybrid(
      toHex(ciphertext),
      toHex(nonce),
      toHex(authorPublicKey),
      [{ reader_id: 'did:ledger:reader', wrapped_dek: wrappedDek }],
      'did:ledger:reader',
      readerSecret,
    );

    expect(decrypted).toEqual({ full_name: 'Ada', address: '1 Main' });
  });

  it('decrypts every hybrid KEM wrap vector with a reader keyring', async () => {
    for (const vector of loadVectors()) {
      const keyring = readerKeyringFromSecrets({
        x25519SecretKeyHex: vector.reader_x25519_secret_hex,
        mlkemSeedHex: vector.reader_mlkem_seed_hex,
      });
      const publicKeys = readerKeyringPublicKeys(keyring);
      expect(publicKeys.x25519PublicKeyHex).toBe(vector.reader_x25519_public_key_hex);
      expect(publicKeys.mlkemPublicKeyHex).toBe(vector.reader_mlkem_public_key_hex);
      expect(publicKeys.mlkemPrivateKeyHex).toBe(vector.reader_mlkem_seed_hex);

      const dek = fromHex(vector.dek_hex);
      const nonce = new Uint8Array(24).fill(0x19);
      const plaintext = new TextEncoder().encode(
        JSON.stringify({ full_name: 'Grace', address: '2 Quantum Way' }),
      );
      const ciphertext = xchacha20poly1305(dek, nonce).encrypt(plaintext);
      const authorPublicKeyHex =
        vector.author_x25519_public_key_hex ??
        toHex(x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)));

      const decrypted = await decryptKycAsHolderHybrid(
        toHex(ciphertext),
        toHex(nonce),
        authorPublicKeyHex,
        [{ reader_id: vector.reader_did, wrapped_dek: vector.expected_wrapped_dek_hex }],
        vector.reader_did,
        keyring.x25519SecretKey,
        {
          readerKeyring: keyring,
          wrapContext: vector.wrap_context,
          readerDid: vector.reader_did,
        },
      );

      expect(decrypted).toEqual({ full_name: 'Grace', address: '2 Quantum Way' });
    }
  });

  it('round-trips the browser envelope with legacy 12-byte nonces', async () => {
    const authorSecret = new Uint8Array(32).fill(0x62);
    const authorPublicKey = x25519.getPublicKey(authorSecret);
    const readerKeyring = generateReaderKeyring();

    const envelope = await encryptKycDataHybrid(
      { full_name: 'Alan', address: '3 Turing St' },
      toHex(readerKeyring.x25519PublicKey),
      authorSecret,
      toHex(authorPublicKey),
      'did:ledger:author',
      'did:ledger:admin',
      'entry-1',
    );

    const decrypted = await decryptKycAsHolderHybrid(
      envelope.ciphertextHex,
      envelope.nonceHex,
      envelope.authorPublicKeyHex,
      envelope.keyWrappedSecrets,
      'did:ledger:author',
      authorSecret,
    );

    expect(decrypted).toEqual({ full_name: 'Alan', address: '3 Turing St' });
  });

  it('leaves malformed hybrid wraps failing closed', async () => {
    const readerKeyring = generateReaderKeyring();
    const authorSecret = new Uint8Array(32).fill(0x63);
    const authorPublicKey = x25519.getPublicKey(authorSecret);
    const dek = new Uint8Array(32).fill(0x44);
    const nonce = new Uint8Array(24).fill(0x1a);
    const plaintext = new TextEncoder().encode(JSON.stringify({ full_name: 'X', address: 'Y' }));
    const ciphertext = xchacha20poly1305(dek, nonce).encrypt(plaintext);
    const malformed = `${'02'}${'00'.repeat(1160)}`;

    const decrypted = await decryptKycAsHolderHybrid(
      toHex(ciphertext),
      toHex(nonce),
      toHex(authorPublicKey),
      [{ reader_id: 'did:ledger:reader', wrapped_dek: malformed }],
      'did:ledger:reader',
      readerKeyring.x25519SecretKey,
      {
        readerKeyring,
        wrapContext: 'context',
        readerDid: 'did:ledger:reader',
      },
    );

    expect(decrypted).toBeNull();
  });
});
