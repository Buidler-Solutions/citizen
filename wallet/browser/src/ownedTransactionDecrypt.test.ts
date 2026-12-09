import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { xchacha20poly1305 } from '@noble/ciphers/chacha.js';
import { x25519 } from '@noble/curves/ed25519.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { describe, expect, it } from 'vitest';

import { chacha20Poly1305Encrypt } from './chacha20poly1305';
import {
  decryptOwnedTransactionPayload,
  deriveReaderMlkemSeed,
  ownedTransactionWrapKind,
  unwrapOwnedTransactionDek,
} from './ownedTransactionDecrypt';
import { readerKeyringFromSecrets, readerKeyringPublicKeys, wrapDekHybrid } from './pqkem';

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

function fromHex(hex: string): Uint8Array {
  const bytes = new Uint8Array(hex.length / 2);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = parseInt(hex.slice(index * 2, index * 2 + 2), 16);
  }
  return bytes;
}

function loadHybridVectors(): Array<Record<string, string>> {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const fixturePath = path.resolve(
    testDir,
    '../../../citizen-protocol/docs/test-vectors/pq/dek_wrap_hybrid.json',
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8')).vectors;
}

describe('owned transaction decrypt', () => {
  it('unwraps every Rust hybrid wrap vector with the reader seed', () => {
    for (const vector of loadHybridVectors()) {
      const authorPublicKeyHex = toHex(
        x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)),
      );
      expect(ownedTransactionWrapKind(vector.expected_wrapped_dek_hex)).toBe('hybrid-x25519-mlkem768');

      const dek = unwrapOwnedTransactionDek({
        wrappedDekHex: vector.expected_wrapped_dek_hex,
        readerX25519SecretKey: fromHex(vector.reader_x25519_secret_hex),
        authorX25519PublicKeyHex: authorPublicKeyHex,
        wrapContext: vector.wrap_context,
        readerDid: vector.reader_did,
        readerMlkemSeedHex: vector.reader_mlkem_seed_hex,
      });

      expect(toHex(dek)).toBe(vector.dek_hex);
    }
  });

  it('round-trips a hybrid wrap using the wallet-derived ML-KEM reader seed', () => {
    const walletSecret = new Uint8Array(32).fill(7);
    const authorSecret = new Uint8Array(32).fill(9);
    const authorPublicKeyHex = toHex(x25519.getPublicKey(authorSecret));

    const derivedSeedHex = toHex(deriveReaderMlkemSeed(walletSecret));
    const readerKeyring = readerKeyringFromSecrets({
      x25519SecretKeyHex: toHex(walletSecret),
      mlkemSeedHex: derivedSeedHex,
    });
    const readerKeys = readerKeyringPublicKeys(readerKeyring);

    const dek = new Uint8Array(32).fill(3);
    const wrapContext = 'entry-123:did:key:x25519:reader';
    const wrappedDekHex = wrapDekHybrid({
      dek,
      authorX25519SecretKey: authorSecret,
      readerX25519PublicKeyHex: readerKeys.x25519PublicKeyHex,
      readerMlkemPublicKeyHex: readerKeys.mlkemPublicKeyHex,
      wrapContext,
      readerDid: 'did:key:x25519:reader',
    });

    expect(wrappedDekHex.length / 2).toBe(1161);
    const unwrapped = unwrapOwnedTransactionDek({
      wrappedDekHex,
      readerX25519SecretKey: walletSecret,
      authorX25519PublicKeyHex: authorPublicKeyHex,
      wrapContext,
      readerDid: 'did:key:x25519:reader',
    });
    expect(toHex(unwrapped)).toBe(toHex(dek));
  });

  it('rejects a hybrid wrap without a wrap context', () => {
    const vector = loadHybridVectors()[0];
    expect(() =>
      unwrapOwnedTransactionDek({
        wrappedDekHex: vector.expected_wrapped_dek_hex,
        readerX25519SecretKey: fromHex(vector.reader_x25519_secret_hex),
        authorX25519PublicKeyHex: toHex(
          x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)),
        ),
        wrapContext: '',
        readerDid: vector.reader_did,
        readerMlkemSeedHex: vector.reader_mlkem_seed_hex,
      }),
    ).toThrow(/wrapContext/);
  });

  it('round-trips legacy ChaCha and XChaCha wraps', () => {
    const readerSecret = new Uint8Array(32).fill(11);
    const authorSecret = new Uint8Array(32).fill(13);
    const authorPublicKeyHex = toHex(x25519.getPublicKey(authorSecret));
    const wrapKey = sha256(x25519.getSharedSecret(readerSecret, x25519.getPublicKey(authorSecret)));
    const dek = new Uint8Array(32).fill(5);

    const chachaNonce = new Uint8Array(12).fill(1);
    const chachaWrapped = new Uint8Array([
      ...chachaNonce,
      ...chacha20Poly1305Encrypt(wrapKey, chachaNonce, dek),
    ]);
    expect(ownedTransactionWrapKind(toHex(chachaWrapped))).toBe('legacy-x25519-chacha');
    expect(
      toHex(
        unwrapOwnedTransactionDek({
          wrappedDekHex: toHex(chachaWrapped),
          readerX25519SecretKey: readerSecret,
          authorX25519PublicKeyHex: authorPublicKeyHex,
          wrapContext: '',
          readerDid: '',
        }),
      ),
    ).toBe(toHex(dek));

    const xchachaNonce = new Uint8Array(24).fill(2);
    const xchachaWrapped = new Uint8Array([
      ...xchachaNonce,
      ...xchacha20poly1305(wrapKey, xchachaNonce).encrypt(dek),
    ]);
    expect(ownedTransactionWrapKind(toHex(xchachaWrapped))).toBe('legacy-x25519-xchacha');
    expect(
      toHex(
        unwrapOwnedTransactionDek({
          wrappedDekHex: toHex(xchachaWrapped),
          readerX25519SecretKey: readerSecret,
          authorX25519PublicKeyHex: authorPublicKeyHex,
          wrapContext: '',
          readerDid: '',
        }),
      ),
    ).toBe(toHex(dek));
  });

  it('flags unknown wrap lengths and rejects wrong reader keys', () => {
    expect(ownedTransactionWrapKind('00ff')).toBe('unsupported');
    expect(ownedTransactionWrapKind('zz')).toBe('unsupported');

    const readerSecret = new Uint8Array(32).fill(17);
    const otherReaderSecret = new Uint8Array(32).fill(19);
    const authorSecret = new Uint8Array(32).fill(23);
    const authorPublicKeyHex = toHex(x25519.getPublicKey(authorSecret));
    const wrapKey = sha256(x25519.getSharedSecret(readerSecret, x25519.getPublicKey(authorSecret)));
    const nonce = new Uint8Array(12).fill(4);
    const wrappedDekHex = toHex(
      new Uint8Array([...nonce, ...chacha20Poly1305Encrypt(wrapKey, nonce, new Uint8Array(32).fill(1))]),
    );

    expect(() =>
      unwrapOwnedTransactionDek({
        wrappedDekHex,
        readerX25519SecretKey: otherReaderSecret,
        authorX25519PublicKeyHex: authorPublicKeyHex,
        wrapContext: '',
        readerDid: '',
      }),
    ).toThrow(/unwrap failed/);
  });

  it('decrypts 12-byte and 24-byte nonce payloads', () => {
    const dek = new Uint8Array(32).fill(29);
    const plaintext = new TextEncoder().encode('{"hello":"citizen"}');

    const chachaNonce = new Uint8Array(12).fill(6);
    const chachaCiphertext = chacha20Poly1305Encrypt(dek, chachaNonce, plaintext);
    expect(
      new TextDecoder().decode(
        decryptOwnedTransactionPayload({
          dek,
          nonceHex: toHex(chachaNonce),
          ciphertextHex: toHex(chachaCiphertext),
        }),
      ),
    ).toBe('{"hello":"citizen"}');

    const xchachaNonce = new Uint8Array(24).fill(8);
    const xchachaCiphertext = xchacha20poly1305(dek, xchachaNonce).encrypt(plaintext);
    expect(
      new TextDecoder().decode(
        decryptOwnedTransactionPayload({
          dek,
          nonceHex: toHex(xchachaNonce),
          ciphertextHex: toHex(xchachaCiphertext),
        }),
      ),
    ).toBe('{"hello":"citizen"}');

    expect(() =>
      decryptOwnedTransactionPayload({
        dek,
        nonceHex: toHex(new Uint8Array(16)),
        ciphertextHex: toHex(xchachaCiphertext),
      }),
    ).toThrow(/nonce must be 12 or 24 bytes/);
  });
});
