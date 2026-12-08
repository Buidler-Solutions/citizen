import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  generateHybridKeyring,
  hybridPublicKeys,
  signHybrid,
  verifyHybrid
} from "../dist/esm/pqsign.js";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(scriptDir, "../../..");
const protocolManifest = path.join(repoRoot, "citizen-protocol", "Cargo.toml");

function runRust(request) {
  const result = spawnSync(
    "cargo",
    [
      "run",
      "--quiet",
      "--manifest-path",
      protocolManifest,
      "-p",
      "citizen-pqsign",
      "--bin",
      "pqsign_interop"
    ],
    { input: JSON.stringify(request), encoding: "utf8", cwd: repoRoot }
  );
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(`pqsign_interop exited ${result.status}: ${result.stderr}`);
  }
  return JSON.parse(result.stdout);
}

function assertEqual(actual, expected, label) {
  if (actual !== expected) {
    throw new Error(`${label} mismatch: expected ${expected}, got ${actual}`);
  }
}

function typescriptSignsRustVerifies() {
  const keyring = generateHybridKeyring();
  const publicKeys = hybridPublicKeys(keyring);
  const domain = "citizen.entry.v2";
  const message = "interop-typescript-to-rust";
  const signature = signHybrid({ keyring, domain, message });

  const verified = runRust({
    operation: "verify",
    ed25519_public_key_hex: publicKeys.ed25519PublicKeyHex,
    mldsa_public_key_hex: publicKeys.mldsaPublicKeyHex,
    domain,
    message_utf8: message,
    signature
  });
  assertEqual(verified.valid, true, "Rust verification of the TypeScript signature");

  const rejected = runRust({
    operation: "verify",
    ed25519_public_key_hex: publicKeys.ed25519PublicKeyHex,
    mldsa_public_key_hex: publicKeys.mldsaPublicKeyHex,
    domain,
    message_utf8: "interop-typescript-to-rust-tampered",
    signature
  });
  assertEqual(rejected.valid, false, "Rust rejection of a mismatched message");
}

function rustSignsTypescriptVerifies() {
  const keyring = generateHybridKeyring();
  const publicKeys = hybridPublicKeys(keyring);
  const domain = "citizen.vote.v1";
  const message = "interop-rust-to-typescript";

  const signed = runRust({
    operation: "sign",
    ed25519_seed_hex: Buffer.from(keyring.ed25519Seed).toString("hex"),
    mldsa_seed_hex: Buffer.from(keyring.mldsaSeed).toString("hex"),
    domain,
    message_utf8: message
  });

  verifyHybrid({
    publicKeys,
    domain,
    message,
    signature: signed.signature
  });

  let rejected = false;
  try {
    verifyHybrid({
      publicKeys,
      domain,
      message: "interop-rust-to-typescript-tampered",
      signature: signed.signature
    });
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error("TypeScript must reject a mismatched message");
  }
}

typescriptSignsRustVerifies();
console.log("ok: TypeScript signed, Rust verified");
rustSignsTypescriptVerifies();
console.log("ok: Rust signed, TypeScript verified");
console.log("pqsign interop e2e passed");
