import { createPrivateKey, createPublicKey } from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const protocolDir = path.resolve(scriptDir, "..");
const wasmPath = path.join(
  protocolDir,
  "target/wasm32-unknown-unknown/release/citizen_pq_wasm.wasm"
);
const vectorPath = path.join(protocolDir, "docs/test-vectors/pq/dek_wrap_hybrid.json");

const vectors = JSON.parse(readFileSync(vectorPath, "utf8")).vectors;
const wasmBytes = readFileSync(wasmPath);
const { instance } = await WebAssembly.instantiate(wasmBytes, {});
const { memory, pq_alloc, pq_dealloc, pq_wrap, pq_unwrap, pq_mlkem_public_key } =
  instance.exports;
const encoder = new TextEncoder();
const X25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b656e04220420", "hex");

function deriveX25519PublicHex(secretHex) {
  const privateKey = createPrivateKey({
    key: Buffer.concat([X25519_PKCS8_PREFIX, Buffer.from(secretHex, "hex")]),
    format: "der",
    type: "pkcs8"
  });
  const publicDer = createPublicKey(privateKey).export({ format: "der", type: "spki" });
  return publicDer.subarray(publicDer.length - 32).toString("hex");
}

function assertEqual(actual, expected, label) {
  if (actual !== expected) {
    throw new Error(`${label} mismatch: expected ${expected}, got ${actual}`);
  }
}

function alloc(bytes) {
  const ptr = pq_alloc(bytes.length);
  new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
  return ptr;
}

function read(ptr, length) {
  return Buffer.from(new Uint8Array(memory.buffer, ptr, length));
}

function hexBytes(hex) {
  return new Uint8Array(Buffer.from(hex, "hex"));
}

for (const vector of vectors) {
  const authorPublicHex =
    vector.author_x25519_public_key_hex ??
    deriveX25519PublicHex(vector.author_x25519_secret_hex);

  const dekPtr = alloc(hexBytes(vector.dek_hex));
  const authorSecretPtr = alloc(hexBytes(vector.author_x25519_secret_hex));
  const readerPublicPtr = alloc(hexBytes(vector.reader_x25519_public_key_hex));
  const mlkemPublicHex = vector.reader_mlkem_public_key_hex;
  const mlkemPublicPtr = alloc(encoder.encode(mlkemPublicHex));
  const contextBytes = encoder.encode(vector.wrap_context);
  const contextPtr = alloc(contextBytes);
  const readerDidBytes = encoder.encode(vector.reader_did);
  const readerDidPtr = alloc(readerDidBytes);
  const authorPublicPtr = alloc(hexBytes(authorPublicHex));
  const readerSecretPtr = alloc(hexBytes(vector.reader_x25519_secret_hex));
  const seedHex = vector.reader_mlkem_seed_hex;
  const seedPtr = alloc(encoder.encode(seedHex));

  const publicOutCapacity = 1184 * 2;
  const publicOutPtr = pq_alloc(publicOutCapacity);
  const publicLen = pq_mlkem_public_key(seedPtr, seedHex.length, publicOutPtr, publicOutCapacity);
  assertEqual(publicLen, publicOutCapacity, "ML-KEM public key length");
  assertEqual(read(publicOutPtr, publicLen).toString("utf8"), mlkemPublicHex, "ML-KEM public key");

  const unwrapOutCapacity = 64;
  const unwrapOutPtr = pq_alloc(unwrapOutCapacity);
  const wrappedBytes = encoder.encode(vector.expected_wrapped_dek_hex);
  const wrappedPtr = alloc(wrappedBytes);
  const dekLen = pq_unwrap(
    wrappedPtr,
    wrappedBytes.length,
    readerSecretPtr,
    seedPtr,
    seedHex.length,
    authorPublicPtr,
    contextPtr,
    contextBytes.length,
    readerDidPtr,
    readerDidBytes.length,
    unwrapOutPtr,
    unwrapOutCapacity
  );
  assertEqual(dekLen, 64, `unwrap status for ${vector.id}`);
  assertEqual(
    read(unwrapOutPtr, dekLen).toString("utf8"),
    vector.dek_hex,
    `unwrap dek for ${vector.id}`
  );

  if (vector.mlkem_encapsulation_randomness_hex && vector.nonce_hex) {
    const randomnessPtr = alloc(hexBytes(vector.mlkem_encapsulation_randomness_hex));
    const noncePtr = alloc(hexBytes(vector.nonce_hex));
    const wrapOutCapacity = (1 + 24 + 1088 + 32 + 16) * 2;
    const wrapOutPtr = pq_alloc(wrapOutCapacity);
    const wrappedLen = pq_wrap(
      dekPtr,
      authorSecretPtr,
      readerPublicPtr,
      mlkemPublicPtr,
      mlkemPublicHex.length,
      contextPtr,
      contextBytes.length,
      readerDidPtr,
      readerDidBytes.length,
      randomnessPtr,
      noncePtr,
      wrapOutPtr,
      wrapOutCapacity
    );
    assertEqual(wrappedLen, wrapOutCapacity, `wrap status for ${vector.id}`);
    assertEqual(
      read(wrapOutPtr, wrappedLen).toString("utf8"),
      vector.expected_wrapped_dek_hex,
      `deterministic wrap for ${vector.id}`
    );
    pq_dealloc(wrapOutPtr, wrapOutCapacity);
    pq_dealloc(randomnessPtr, 32);
    pq_dealloc(noncePtr, 24);
  }

  const tampered = hexBytes(vector.expected_wrapped_dek_hex);
  tampered[tampered.length - 1] ^= 0x01;
  const tamperedPtr = alloc(tampered);
  const tamperedStatus = pq_unwrap(
    tamperedPtr,
    vector.expected_wrapped_dek_hex.length,
    readerSecretPtr,
    seedPtr,
    seedHex.length,
    authorPublicPtr,
    contextPtr,
    contextBytes.length,
    readerDidPtr,
    readerDidBytes.length,
    unwrapOutPtr,
    unwrapOutCapacity
  );
  if (tamperedStatus >= 0) {
    throw new Error(`tampered wire must fail for ${vector.id}, got ${tamperedStatus}`);
  }

  for (const [ptr, length] of [
    [dekPtr, 32],
    [authorSecretPtr, 32],
    [readerPublicPtr, 32],
    [mlkemPublicPtr, mlkemPublicHex.length],
    [contextPtr, contextBytes.length],
    [readerDidPtr, readerDidBytes.length],
    [authorPublicPtr, 32],
    [readerSecretPtr, 32],
    [seedPtr, seedHex.length],
    [wrappedPtr, wrappedBytes.length],
    [tamperedPtr, tampered.length],
    [publicOutPtr, publicOutCapacity],
    [unwrapOutPtr, unwrapOutCapacity]
  ]) {
    pq_dealloc(ptr, length);
  }
}

console.log(`pq wasm smoke passed for ${vectors.length} vectors`);
