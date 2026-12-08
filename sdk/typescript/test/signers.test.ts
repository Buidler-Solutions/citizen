// @ts-nocheck
import assert from "node:assert/strict";
import test from "node:test";
import { generateKeyPairSync, verify as verifyDetached } from "node:crypto";
import { Ed25519Signer } from "../dist/esm/index.js";

test("Ed25519Signer emits ed25519-prefixed hex signatures", async () => {
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  const privateKeyPem = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
  const signer = new Ed25519Signer({
    signerId: "did:ledger:builder:signer-test",
    privateKeyPem
  });

  assert.equal(await signer.getSignerId(), "did:ledger:builder:signer-test");

  const message = "scheme-prefixed signature format";
  const signature = await signer.sign(message);

  assert.ok(
    signature.startsWith("ed25519:"),
    `signature should carry the ed25519 scheme label: ${signature}`
  );
  const signatureHex = signature.slice("ed25519:".length);
  assert.match(signatureHex, /^[0-9a-f]{128}$/);

  const valid = verifyDetached(
    null,
    Buffer.from(message, "utf8"),
    publicKey,
    Buffer.from(signatureHex, "hex")
  );
  assert.equal(valid, true, "hex payload must verify as a detached Ed25519 signature");
});
