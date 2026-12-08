import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { x25519 } from "@noble/curves/ed25519.js";

import {
  generateReaderKeyring,
  readerKeyringPublicKeys,
  unwrapDekHybrid,
  wrapDekHybrid
} from "../dist/esm/pqkem.js";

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
      "citizen-wallet",
      "--bin",
      "pqkem_interop"
    ],
    { input: JSON.stringify(request), encoding: "utf8", cwd: repoRoot }
  );
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(`pqkem_interop exited ${result.status}: ${result.stderr}`);
  }
  return JSON.parse(result.stdout);
}

function toHex(bytes) {
  return Buffer.from(bytes).toString("hex");
}

function assertEqual(actual, expected, label) {
  if (actual !== expected) {
    throw new Error(`${label} mismatch: expected ${expected}, got ${actual}`);
  }
}

function assertWire(wrappedDekHex, label) {
  const wire = Buffer.from(wrappedDekHex, "hex");
  if (wire[0] !== 2) {
    throw new Error(`${label} wire version must be 2, got ${wire[0]}`);
  }
  assertEqual(wire.length, 1 + 24 + 1088 + 32 + 16, `${label} wire length`);
}

function typescriptWrapsRustReads() {
  const rustKeyring = runRust({ operation: "keyring" });
  const authorSecret = new Uint8Array(randomBytes(32));
  const authorPublicHex = toHex(x25519.getPublicKey(authorSecret));
  const dek = new Uint8Array(randomBytes(32));
  const readerDid = `did:key:x25519:${rustKeyring.x25519_public_key_hex}`;
  const wrapContext = `interop-ts-to-rust:${readerDid}`;

  const wrappedDekHex = wrapDekHybrid({
    dek,
    authorX25519SecretKey: authorSecret,
    readerX25519PublicKeyHex: rustKeyring.x25519_public_key_hex,
    readerMlkemPublicKeyHex: rustKeyring.mlkem_public_key_hex,
    wrapContext,
    readerDid
  });
  assertWire(wrappedDekHex, "TypeScript wrap");

  const unwrapped = runRust({
    operation: "unwrap",
    wrapped_dek_hex: wrappedDekHex,
    reader_x25519_secret_hex: rustKeyring.x25519_secret_hex,
    reader_mlkem_seed_hex: rustKeyring.mlkem_private_key_hex,
    author_x25519_public_key_hex: authorPublicHex,
    wrap_context: wrapContext,
    reader_did: readerDid
  });

  assertEqual(unwrapped.dek_hex, toHex(dek), "TypeScript wrap / Rust unwrap DEK");
}

function rustWrapsTypescriptReads() {
  const keyring = generateReaderKeyring();
  const publicKeys = readerKeyringPublicKeys(keyring);
  const authorSecret = new Uint8Array(randomBytes(32));
  const authorPublicHex = toHex(x25519.getPublicKey(authorSecret));
  const dek = new Uint8Array(randomBytes(32));
  const readerDid = `did:key:x25519:${publicKeys.x25519PublicKeyHex}`;
  const wrapContext = `interop-rust-to-ts:${readerDid}`;

  const wrapped = runRust({
    operation: "wrap",
    dek_hex: toHex(dek),
    author_x25519_secret_hex: toHex(authorSecret),
    reader_x25519_public_key_hex: publicKeys.x25519PublicKeyHex,
    reader_mlkem_public_key_hex: publicKeys.mlkemPublicKeyHex,
    wrap_context: wrapContext,
    reader_did: readerDid
  });
  assertWire(wrapped.wrapped_dek_hex, "Rust wrap");

  const unwrapped = unwrapDekHybrid({
    wrappedDekHex: wrapped.wrapped_dek_hex,
    readerKeyring: keyring,
    authorX25519PublicKeyHex: authorPublicHex,
    wrapContext,
    readerDid
  });

  assertEqual(toHex(unwrapped), toHex(dek), "Rust wrap / TypeScript unwrap DEK");
}

function main() {
  typescriptWrapsRustReads();
  console.log("ok: TypeScript wrapped a DEK that Rust unwrapped");
  rustWrapsTypescriptReads();
  console.log("ok: Rust wrapped a DEK that TypeScript unwrapped");
  console.log("pqkem interop e2e passed");
}

main();
