import * as assert from 'node:assert/strict';
import { createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from 'node:crypto';
import { readFileSync } from 'node:fs';
import * as path from 'node:path';
import { test } from 'node:test';

import {
  ENTRY_SIGNING_DOMAIN_V2,
  HYBRID_SIGNATURE_SCHEME_LABEL,
  hybridDid,
  mlDsaKeyringFromSeed,
  signHybrid,
} from './pqsign';

const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex');
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');

const WIRE_PREFIX = `${HYBRID_SIGNATURE_SCHEME_LABEL}:`;
const HYBRID_SIGNATURE_BYTES = 64 + 3309;
const HYBRID_DID_LENGTH =
  'did:key:'.length + HYBRID_SIGNATURE_SCHEME_LABEL.length + 1 + (32 + 1952) * 2;

const dynamicImport = new Function('specifier', 'return import(specifier)') as (
  specifier: string,
) => Promise<unknown>;

function ed25519PrivateKeyFromSeed(seedHex: string) {
  return createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(seedHex, 'hex')]),
    format: 'der',
    type: 'pkcs8',
  });
}

function ed25519PublicKeyHex(privateKey: ReturnType<typeof generateKeyPairSync>['privateKey']) {
  const der = createPublicKey(privateKey).export({ format: 'der', type: 'spki' }) as Buffer;
  return der.subarray(ED25519_SPKI_PREFIX.length).toString('hex');
}

function hybridPreimage(domain: string, message: Buffer): Buffer {
  return Buffer.concat([
    Buffer.from(domain, 'utf8'),
    Buffer.from([0]),
    Buffer.from(HYBRID_SIGNATURE_SCHEME_LABEL, 'utf8'),
    Buffer.from([0]),
    message,
  ]);
}

function loadVectors(): Array<Record<string, string>> {
  const fixturePath = path.resolve(
    __dirname,
    '../../../../citizen-protocol/docs/test-vectors/pq/sig_hybrid.json',
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8')).vectors;
}

test('pqsign reproduces the Rust hybrid signature vectors byte for byte', async () => {
  const { ml_dsa65 } = (await dynamicImport('@noble/post-quantum/ml-dsa.js')) as {
    ml_dsa65: {
      verify(
        signature: Uint8Array,
        message: Uint8Array,
        publicKey: Uint8Array,
      ): boolean;
    };
  };

  for (const vector of loadVectors()) {
    const privateKey = ed25519PrivateKeyFromSeed(vector.ed25519_seed_hex);
    const derivedPublicKeyHex = ed25519PublicKeyHex(privateKey);
    assert.equal(derivedPublicKeyHex, vector.expected_ed25519_public_key_hex);

    const keyring = await mlDsaKeyringFromSeed(vector.mldsa_seed_hex);
    assert.equal(
      Buffer.from(keyring.publicKey).toString('hex'),
      vector.expected_mldsa_public_key_hex,
    );

    const message = Buffer.from(vector.message_utf8, 'utf8');
    const signature = await signHybrid(
      'citizen.sig.v1',
      message,
      (preimage) => sign(null, preimage, privateKey),
      vector.mldsa_seed_hex,
    );
    assert.equal(signature, vector.expected_signature);

    const body = Buffer.from(signature.slice(WIRE_PREFIX.length), 'hex');
    assert.equal(body.length, HYBRID_SIGNATURE_BYTES);
    assert.ok(ml_dsa65.verify(
      new Uint8Array(body.subarray(64)),
      new Uint8Array(hybridPreimage('citizen.sig.v1', message)),
      keyring.publicKey,
    ));
    assert.ok(verify(
      null,
      hybridPreimage('citizen.sig.v1', message),
      createPublicKey(privateKey),
      body.subarray(0, 64),
    ));

    const did = await hybridDid(vector.expected_ed25519_public_key_hex, vector.mldsa_seed_hex);
    assert.equal(did, vector.expected_did);
  }
});

test('pqsign self-verifies a fresh hybrid signature over both halves', async () => {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const { ml_dsa65 } = (await dynamicImport('@noble/post-quantum/ml-dsa.js')) as {
    ml_dsa65: {
      verify(
        signature: Uint8Array,
        message: Uint8Array,
        publicKey: Uint8Array,
      ): boolean;
    };
  };
  const mldsaSeedHex = 'a7'.repeat(32);
  const message = Buffer.from(JSON.stringify({ entry_id: 'e', namespace: 'n' }), 'utf8');

  const signature = await signHybrid(
    ENTRY_SIGNING_DOMAIN_V2,
    message,
    (preimage) => sign(null, preimage, privateKey),
    mldsaSeedHex,
  );

  assert.ok(signature.startsWith(WIRE_PREFIX));
  assert.equal(signature.length, WIRE_PREFIX.length + HYBRID_SIGNATURE_BYTES * 2);
  const body = Buffer.from(signature.slice(WIRE_PREFIX.length), 'hex');
  assert.equal(body.length, HYBRID_SIGNATURE_BYTES);

  const preimage = hybridPreimage(ENTRY_SIGNING_DOMAIN_V2, message);
  assert.ok(verify(null, preimage, publicKey, body.subarray(0, 64)));
  const keyring = await mlDsaKeyringFromSeed(mldsaSeedHex);
  assert.ok(ml_dsa65.verify(
    new Uint8Array(body.subarray(64)),
    new Uint8Array(preimage),
    keyring.publicKey,
  ));

  const did = await hybridDid(ed25519PublicKeyHex(privateKey), mldsaSeedHex);
  assert.ok(did.startsWith(`did:key:${HYBRID_SIGNATURE_SCHEME_LABEL}:`));
  assert.equal(did.length, HYBRID_DID_LENGTH);
});

test('pqsign signing is deterministic and rejects malformed seeds', async () => {
  const { privateKey } = generateKeyPairSync('ed25519');
  const mldsaSeedHex = '5c'.repeat(32);
  const message = Buffer.from('citizen-determinism-check', 'utf8');
  const signOnce = () => signHybrid(
    ENTRY_SIGNING_DOMAIN_V2,
    message,
    (preimage) => sign(null, preimage, privateKey),
    mldsaSeedHex,
  );
  assert.equal(await signOnce(), await signOnce());

  await assert.rejects(
    () => mlDsaKeyringFromSeed('abcd'),
    /ML-DSA-65 seed must be 32 bytes of hex, got 2/,
  );
});
