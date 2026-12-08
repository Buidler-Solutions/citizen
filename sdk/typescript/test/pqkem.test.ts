// @ts-nocheck
import assert from "node:assert/strict";
import test from "node:test";
import { existsSync } from "node:fs";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { x25519 } from "@noble/curves/ed25519.js";
import { ml_kem768 } from "@noble/post-quantum/ml-kem.js";

import {
  HYBRID_KEM_WRAP_ALGORITHM,
  HYBRID_KEM_WRAP_VERSION,
  MLKEM768_CIPHERTEXT_BYTES,
  deriveHybridWrapKey,
  generateReaderKeyring,
  readerKeyringFromSecrets,
  readerKeyringPublicKeys,
  unwrapDekHybrid,
  wrapDekHybrid
} from "../dist/esm/pqkem.js";

function resolveVectorFixturePath(filename) {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const candidatePaths = [
    path.resolve(testDir, "../../../docs/test-vectors/pq", filename),
    path.resolve(testDir, "../../../citizen-protocol/docs/test-vectors/pq", filename)
  ];
  const fixturePath = candidatePaths.find((candidate) => existsSync(candidate));
  if (!fixturePath) {
    throw new Error(`Fixture ${filename} not found in expected test-vector directories`);
  }
  return fixturePath;
}

function toHex(bytes) {
  return Buffer.from(bytes).toString("hex");
}

function fromHex(hex) {
  return new Uint8Array(Buffer.from(hex, "hex"));
}

function loadVectors() {
  const fixturePath = resolveVectorFixturePath("dek_wrap_hybrid.json");
  const document = JSON.parse(readFileSync(fixturePath, "utf8"));
  assert.equal(document.algorithm, HYBRID_KEM_WRAP_ALGORITHM);
  assert.ok(Array.isArray(document.vectors) && document.vectors.length > 0);
  return document.vectors;
}

test("hybrid wrap vectors unwrap and reproduce in TypeScript", () => {
  for (const vector of loadVectors()) {
    const keyring = readerKeyringFromSecrets({
      x25519SecretKeyHex: vector.reader_x25519_secret_hex,
      mlkemSeedHex: vector.reader_mlkem_seed_hex
    });
    const publicKeys = readerKeyringPublicKeys(keyring);
    assert.equal(publicKeys.x25519PublicKeyHex, vector.reader_x25519_public_key_hex);
    assert.equal(publicKeys.mlkemPublicKeyHex, vector.reader_mlkem_public_key_hex);
    assert.equal(publicKeys.mlkemPrivateKeyHex, vector.reader_mlkem_seed_hex);

    const authorPublicKeyHex =
      vector.author_x25519_public_key_hex ??
      toHex(x25519.getPublicKey(fromHex(vector.author_x25519_secret_hex)));

    if (vector.expected_mlkem_ciphertext_hex && vector.expected_wrap_key_hex) {
      const sharedX25519 = x25519.getSharedSecret(
        fromHex(vector.author_x25519_secret_hex),
        fromHex(vector.reader_x25519_public_key_hex)
      );
      const mlkemCiphertext = fromHex(vector.expected_mlkem_ciphertext_hex);
      const sharedMlkem = ml_kem768.decapsulate(mlkemCiphertext, keyring.mlkemSecretKey);

      const wrapKey = deriveHybridWrapKey({
        sharedX25519,
        sharedMlkem,
        mlkemCiphertext,
        wrapContext: vector.wrap_context,
        readerDid: vector.reader_did
      });
      assert.equal(toHex(wrapKey), vector.expected_wrap_key_hex);
    }

    const dek = unwrapDekHybrid({
      wrappedDekHex: vector.expected_wrapped_dek_hex,
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicKeyHex,
      wrapContext: vector.wrap_context,
      readerDid: vector.reader_did
    });
    assert.equal(toHex(dek), vector.dek_hex, `unwrap mismatch for ${vector.id}`);
  }
});

test("hybrid wrap round-trips with fresh randomness", () => {
  const authorSecret = new Uint8Array(32).fill(0x51);
  const authorPublicHex = toHex(x25519.getPublicKey(authorSecret));
  const keyring = generateReaderKeyring();
  const publicKeys = readerKeyringPublicKeys(keyring);
  const dek = new Uint8Array(32).fill(0x0d);
  const wrapContext = "44444444-4444-4444-4444-444444444444:reader";

  const first = wrapDekHybrid({
    dek,
    authorX25519SecretKey: authorSecret,
    readerX25519PublicKeyHex: publicKeys.x25519PublicKeyHex,
    readerMlkemPublicKeyHex: publicKeys.mlkemPublicKeyHex,
    wrapContext,
    readerDid: "reader"
  });
  const second = wrapDekHybrid({
    dek,
    authorX25519SecretKey: authorSecret,
    readerX25519PublicKeyHex: publicKeys.x25519PublicKeyHex,
    readerMlkemPublicKeyHex: publicKeys.mlkemPublicKeyHex,
    wrapContext,
    readerDid: "reader"
  });

  assert.notEqual(first, second, "hybrid wraps must use fresh randomness");

  const wire = fromHex(first);
  assert.equal(wire[0], HYBRID_KEM_WRAP_VERSION);
  assert.equal(
    wire.length,
    1 + 24 + MLKEM768_CIPHERTEXT_BYTES + 32 + 16,
    "wire format must be version || nonce || mlkem ciphertext || ciphertext"
  );

  for (const wrappedDekHex of [first, second]) {
    const unwrapped = unwrapDekHybrid({
      wrappedDekHex,
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "reader"
    });
    assert.equal(toHex(unwrapped), toHex(dek));
  }
});

test("hybrid unwrap rejects context, reader, and tamper mismatches", () => {
  const authorSecret = new Uint8Array(32).fill(0x52);
  const authorPublicHex = toHex(x25519.getPublicKey(authorSecret));
  const keyring = generateReaderKeyring();
  const publicKeys = readerKeyringPublicKeys(keyring);
  const dek = new Uint8Array(32).fill(0x0e);
  const wrapContext = "entry-id:reader";

  const wrapped = wrapDekHybrid({
    dek,
    authorX25519SecretKey: authorSecret,
    readerX25519PublicKeyHex: publicKeys.x25519PublicKeyHex,
    readerMlkemPublicKeyHex: publicKeys.mlkemPublicKeyHex,
    wrapContext,
    readerDid: "reader"
  });

  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: wrapped,
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext: "other-entry:reader",
      readerDid: "reader"
    })
  );

  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: wrapped,
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "other-reader"
    })
  );

  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: wrapped,
      readerKeyring: generateReaderKeyring(),
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "reader"
    })
  );

  const tampered = fromHex(wrapped);
  tampered[tampered.length - 1] ^= 0x01;
  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: toHex(tampered),
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "reader"
    })
  );

  const wrongVersion = fromHex(wrapped);
  wrongVersion[0] = 1;
  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: toHex(wrongVersion),
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "reader"
    })
  );

  assert.throws(() =>
    unwrapDekHybrid({
      wrappedDekHex: "0011",
      readerKeyring: keyring,
      authorX25519PublicKeyHex: authorPublicHex,
      wrapContext,
      readerDid: "reader"
    })
  );
});
