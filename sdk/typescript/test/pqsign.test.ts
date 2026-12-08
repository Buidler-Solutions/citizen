// @ts-nocheck
import assert from "node:assert/strict";
import test from "node:test";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  COMMIT_PROOF_SIGNING_DOMAIN,
  HYBRID_SIGNATURE_SCHEME_LABEL,
  HYBRID_SIGNATURE_BYTES,
  PREVOTE_SIGNING_DOMAIN,
  commitProofSigningMessage,
  prevoteSigningMessage,
  generateHybridKeyring,
  hybridKeyringFromSeeds,
  hybridPublicKeys,
  signHybrid,
  verifyHybrid
} from "../dist/esm/pqsign.js";

function resolveVectorPath(filename) {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const candidates = [
    path.resolve(testDir, "../../../docs/test-vectors/pq", filename),
    path.resolve(testDir, "../../../citizen-protocol/docs/test-vectors/pq", filename)
  ];
  const fixturePath = candidates.find((candidate) => existsSync(candidate));
  if (!fixturePath) {
    throw new Error(`Fixture ${filename} not found in expected test-vector directories`);
  }
  return fixturePath;
}

function loadVector() {
  const document = JSON.parse(readFileSync(resolveVectorPath("sig_hybrid.json"), "utf8"));
  return { document, vector: document.vectors[0] };
}

test("TypeScript verifies the Rust hybrid signature vector", () => {
  const { document, vector } = loadVector();
  const keyring = hybridKeyringFromSeeds({
    ed25519SeedHex: vector.ed25519_seed_hex,
    mldsaSeedHex: vector.mldsa_seed_hex
  });
  const publicKeys = hybridPublicKeys(keyring);
  assert.equal(publicKeys.ed25519PublicKeyHex, vector.expected_ed25519_public_key_hex);
  assert.equal(publicKeys.mldsaPublicKeyHex, vector.expected_mldsa_public_key_hex);
  assert.equal(publicKeys.did, vector.expected_did);

  verifyHybrid({
    publicKeys,
    domain: document.domain,
    message: vector.message_utf8,
    signature: vector.expected_signature
  });
});

test("TypeScript hybrid signatures round-trip with hedged ML-DSA and verify in the Rust domain", () => {
  const keyring = generateHybridKeyring();
  const publicKeys = hybridPublicKeys(keyring);
  const message = "citizen-hybrid-signature-round-trip";
  const domain = "citizen.entry.v2";

  const first = signHybrid({ keyring, domain, message });
  const second = signHybrid({ keyring, domain, message });
  assert.ok(first.startsWith(`${HYBRID_SIGNATURE_SCHEME_LABEL}:`));
  assert.equal(
    first.length,
    HYBRID_SIGNATURE_SCHEME_LABEL.length + 1 + HYBRID_SIGNATURE_BYTES * 2
  );
  assert.notEqual(first, second, "hedged ML-DSA signatures must use fresh randomness");

  for (const signature of [first, second]) {
    verifyHybrid({ publicKeys, domain, message, signature });
  }
});

test("TypeScript hybrid verification rejects tampering, foreign domains, and stripped components", () => {
  const { document, vector } = loadVector();
  const keyring = hybridKeyringFromSeeds({
    ed25519SeedHex: vector.ed25519_seed_hex,
    mldsaSeedHex: vector.mldsa_seed_hex
  });
  const publicKeys = hybridPublicKeys(keyring);

  assert.throws(() =>
    verifyHybrid({
      publicKeys,
      domain: document.domain,
      message: "tampered message",
      signature: vector.expected_signature
    })
  );

  assert.throws(() =>
    verifyHybrid({
      publicKeys,
      domain: "citizen.entry.v2",
      message: vector.message_utf8,
      signature: vector.expected_signature
    })
  );

  const signatureBytes = Buffer.from(
    vector.expected_signature.slice(HYBRID_SIGNATURE_SCHEME_LABEL.length + 1),
    "hex"
  );
  const stripped = `${HYBRID_SIGNATURE_SCHEME_LABEL}:${signatureBytes.subarray(0, 64).toString("hex")}`;
  assert.throws(() =>
    verifyHybrid({
      publicKeys,
      domain: document.domain,
      message: vector.message_utf8,
      signature: stripped
    })
  );

  const zeroed = Buffer.from(signatureBytes);
  zeroed.fill(0, 64);
  assert.throws(() =>
    verifyHybrid({
      publicKeys,
      domain: document.domain,
      message: vector.message_utf8,
      signature: `${HYBRID_SIGNATURE_SCHEME_LABEL}:${zeroed.toString("hex")}`
    })
  );

  assert.throws(() =>
    verifyHybrid({
      publicKeys,
      domain: document.domain,
      message: vector.message_utf8,
      signature: `ed25519:${signatureBytes.toString("hex")}`
    })
  );

  const otherKeys = hybridPublicKeys(generateHybridKeyring());
  assert.throws(() =>
    verifyHybrid({
      publicKeys: otherKeys,
      domain: document.domain,
      message: vector.message_utf8,
      signature: vector.expected_signature
    })
  );
});

test("consensus message builders match the Rust canonical strings", () => {
  assert.equal(
    prevoteSigningMessage(42, "sha256:abc", "validator-alpha"),
    '{"block_hash":"sha256:abc","height":42,"validator_id":"validator-alpha"}'
  );
  assert.equal(
    commitProofSigningMessage(42, "sha256:abc"),
    '{"block_hash":"sha256:abc","height":42}'
  );
  assert.equal(PREVOTE_SIGNING_DOMAIN, "citizen.prevote.v1");
  assert.equal(COMMIT_PROOF_SIGNING_DOMAIN, "citizen.commit.v1");
});

test("hybrid signatures verify per consensus domain and not across domains", () => {
  const keyring = generateHybridKeyring();
  const publicKeys = hybridPublicKeys(keyring);
  const prevote = prevoteSigningMessage(7, "sha256:block", "validator-a");
  const signature = signHybrid({ keyring, domain: PREVOTE_SIGNING_DOMAIN, message: prevote });

  verifyHybrid({ publicKeys, domain: PREVOTE_SIGNING_DOMAIN, message: prevote, signature });
  assert.throws(() =>
    verifyHybrid({ publicKeys, domain: COMMIT_PROOF_SIGNING_DOMAIN, message: prevote, signature })
  );
});
