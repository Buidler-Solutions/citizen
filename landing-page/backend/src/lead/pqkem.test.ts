import * as assert from 'node:assert/strict';
import { createPrivateKey, createPublicKey, diffieHellman } from 'node:crypto';
import { readFileSync } from 'node:fs';
import * as path from 'node:path';
import { test } from 'node:test';

import {
  HYBRID_KEM_WRAP_VERSION,
  decryptPayloadXChaCha,
  encryptPayloadXChaCha,
  unwrapDekHybridWithReaderSeed,
  wrapDekHybridWithSharedSecret,
} from './pqkem';

const X25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b656e04220420', 'hex');
const X25519_SPKI_PREFIX = Buffer.from('302a300506032b656e032100', 'hex');

function x25519PrivateKey(secretHex: string) {
  return createPrivateKey({
    key: Buffer.concat([X25519_PKCS8_PREFIX, Buffer.from(secretHex, 'hex')]),
    format: 'der',
    type: 'pkcs8',
  });
}

function x25519PublicKey(publicHex: string) {
  return createPublicKey({
    key: Buffer.concat([X25519_SPKI_PREFIX, Buffer.from(publicHex, 'hex')]),
    format: 'der',
    type: 'spki',
  });
}

function x25519PublicKeyHexFromSecret(secretHex: string): string {
  const publicDer = createPublicKey(x25519PrivateKey(secretHex)).export({
    format: 'der',
    type: 'spki',
  }) as Buffer;
  return publicDer.subarray(publicDer.length - 32).toString('hex');
}

function loadVectors(): Array<Record<string, string>> {
  const fixturePath = path.resolve(
    __dirname,
    '../../../../citizen-protocol/docs/test-vectors/pq/dek_wrap_hybrid.json',
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8')).vectors;
}

test('backend unwraps every hybrid KEM wrap vector', async () => {
  for (const vector of loadVectors()) {
    const authorPublicKeyHex =
      vector.author_x25519_public_key_hex ??
      x25519PublicKeyHexFromSecret(vector.author_x25519_secret_hex);
    const sharedSecret = diffieHellman({
      privateKey: x25519PrivateKey(vector.reader_x25519_secret_hex),
      publicKey: x25519PublicKey(authorPublicKeyHex),
    });

    const dek = await unwrapDekHybridWithReaderSeed({
      wrappedDekHex: vector.expected_wrapped_dek_hex,
      sharedX25519: new Uint8Array(sharedSecret),
      readerMlkemSeedHex: vector.reader_mlkem_seed_hex,
      wrapContext: vector.wrap_context,
      readerDid: vector.reader_did,
    });

    assert.equal(dek.toString('hex'), vector.dek_hex, `unwrap mismatch for ${vector.id}`);
  }
});

test('backend wraps with fresh randomness and unwraps its own output', async () => {
  const vector = loadVectors()[0];
  const authorSecretHex = '64'.repeat(32);
  const authorPublicKeyHex = x25519PublicKeyHexFromSecret(authorSecretHex);
  const sharedWithReader = diffieHellman({
    privateKey: x25519PrivateKey(authorSecretHex),
    publicKey: x25519PublicKey(vector.reader_x25519_public_key_hex),
  });
  const sharedWithAuthor = diffieHellman({
    privateKey: x25519PrivateKey(vector.reader_x25519_secret_hex),
    publicKey: x25519PublicKey(authorPublicKeyHex),
  });

  const dek = Buffer.from('0d'.repeat(32), 'hex');
  const wrapContext = `55555555-5555-5555-5555-555555555555:${vector.reader_did}`;
  const wrappedDek = await wrapDekHybridWithSharedSecret({
    dek,
    sharedX25519: new Uint8Array(sharedWithReader),
    readerMlkemPublicKeyHex: vector.reader_mlkem_public_key_hex,
    wrapContext,
    readerDid: vector.reader_did,
  });

  const wire = Buffer.from(wrappedDek, 'hex');
  assert.equal(wire[0], HYBRID_KEM_WRAP_VERSION);
  assert.equal(wire.length, 1 + 24 + 1088 + 32 + 16);

  const unwrapped = await unwrapDekHybridWithReaderSeed({
    wrappedDekHex: wrappedDek,
    sharedX25519: new Uint8Array(sharedWithAuthor),
    readerMlkemSeedHex: vector.reader_mlkem_seed_hex,
    wrapContext,
    readerDid: vector.reader_did,
  });
  assert.equal(unwrapped.toString('hex'), dek.toString('hex'));
});

test('backend XChaCha payload round-trips and rejects tampering', async () => {
  const dek = Buffer.from('1e'.repeat(32), 'hex');
  const plaintext = Buffer.from(JSON.stringify({ full_name: 'Ada', address: '5 Relay Rd' }), 'utf8');

  const sealed = await encryptPayloadXChaCha(dek, plaintext);
  assert.equal(Buffer.from(sealed.nonceHex, 'hex').length, 24);

  const decrypted = await decryptPayloadXChaCha(dek, sealed.nonceHex, sealed.ciphertextHex);
  assert.ok(decrypted);
  assert.equal(decrypted.toString('utf8'), plaintext.toString('utf8'));

  const tampered = Buffer.from(sealed.ciphertextHex, 'hex');
  tampered[tampered.length - 1] ^= 0x01;
  const rejected = await decryptPayloadXChaCha(dek, sealed.nonceHex, tampered.toString('hex'));
  assert.equal(rejected, null);
});
