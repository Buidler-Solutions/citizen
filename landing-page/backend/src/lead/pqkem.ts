import { randomBytes } from 'node:crypto';

export const HYBRID_KEM_WRAP_ALGORITHM = 'x25519-mlkem768-hkdfsha256-xchacha20poly1305';
export const HYBRID_KEM_WRAP_VERSION = 2;

const MLKEM768_PUBLIC_KEY_BYTES = 1184;
const MLKEM768_CIPHERTEXT_BYTES = 1088;
const MLKEM768_SEED_BYTES = 64;
const HYBRID_WRAP_INFO_PREFIX = 'citizen.pq.wrap.v1';
const XCHACHA_NONCE_BYTES = 24;
const DEK_BYTES = 32;
const WRAP_KEY_BYTES = 32;

type MlKemModule = {
  keygen(seed: Uint8Array): { publicKey: Uint8Array; secretKey: Uint8Array };
  encapsulate(publicKey: Uint8Array): { cipherText: Uint8Array; sharedSecret: Uint8Array };
  decapsulate(cipherText: Uint8Array, secretKey: Uint8Array): Uint8Array;
};

type ChachaModule = {
  xchacha20poly1305: (
    key: Uint8Array,
    nonce: Uint8Array,
  ) => { encrypt(plaintext: Uint8Array): Uint8Array; decrypt(ciphertext: Uint8Array): Uint8Array };
};

type HkdfModule = {
  hkdf: (
    hash: unknown,
    ikm: Uint8Array,
    salt: Uint8Array | undefined,
    info: Uint8Array,
    length: number,
  ) => Uint8Array;
  sha256: unknown;
};

const dynamicImport = new Function('specifier', 'return import(specifier)') as (
  specifier: string,
) => Promise<Record<string, unknown>>;

type NobleModules = {
  mlKem: MlKemModule;
  hkdfModule: HkdfModule;
  chacha: ChachaModule;
};

let nobleModules: Promise<NobleModules> | null = null;

function loadNobleModules(): Promise<NobleModules> {
  nobleModules ??= Promise.all([
    dynamicImport('@noble/post-quantum/ml-kem.js'),
    dynamicImport('@noble/hashes/hkdf.js'),
    dynamicImport('@noble/hashes/sha2.js'),
    dynamicImport('@noble/ciphers/chacha.js'),
  ]).then(([mlKem, hkdfModule, sha2Module, chacha]) => ({
    mlKem: (mlKem as unknown as { ml_kem768: MlKemModule }).ml_kem768,
    hkdfModule: {
      hkdf: (hkdfModule as unknown as HkdfModule).hkdf,
      sha256: (sha2Module as unknown as { sha256: unknown }).sha256,
    },
    chacha: chacha as unknown as ChachaModule,
  }));
  return nobleModules;
}

function toBytes(value: Uint8Array | ArrayBuffer): Uint8Array {
  return value instanceof Uint8Array ? value : new Uint8Array(value);
}

function fromHex(hex: string): Uint8Array {
  if (!/^[0-9a-fA-F]*$/.test(hex) || hex.length % 2 !== 0) {
    throw new Error('invalid hex string');
  }
  return new Uint8Array(Buffer.from(hex, 'hex'));
}

function toHex(value: Uint8Array | Buffer): string {
  return Buffer.from(value).toString('hex');
}

const TEXT_ENCODER = new TextEncoder();

export async function deriveHybridWrapKey(params: {
  sharedX25519: Uint8Array;
  sharedMlkem: Uint8Array;
  mlkemCiphertext: Uint8Array;
  wrapContext: string;
  readerDid: string;
}): Promise<Buffer> {
  const { hkdf, sha256 } = (await loadNobleModules()).hkdfModule;
  const ikm = Buffer.concat([
    Buffer.from(params.sharedX25519),
    Buffer.from(params.sharedMlkem),
    Buffer.from(params.mlkemCiphertext),
  ]);
  const contextBytes = TEXT_ENCODER.encode(params.wrapContext);
  const readerBytes = TEXT_ENCODER.encode(params.readerDid);
  const prefixBytes = TEXT_ENCODER.encode(HYBRID_WRAP_INFO_PREFIX);
  const info = Buffer.concat([
    Buffer.from(prefixBytes),
    Buffer.from([0]),
    Buffer.from(contextBytes),
    Buffer.from([0]),
    Buffer.from(readerBytes),
  ]);
  return Buffer.from(hkdf(sha256, ikm, undefined, info, WRAP_KEY_BYTES));
}

export async function wrapDekHybridWithSharedSecret(params: {
  dek: Uint8Array;
  sharedX25519: Uint8Array;
  readerMlkemPublicKeyHex: string;
  wrapContext: string;
  readerDid: string;
}): Promise<string> {
  const modules = await loadNobleModules();
  const readerMlkemPublicKey = fromHex(params.readerMlkemPublicKeyHex);
  if (readerMlkemPublicKey.length !== MLKEM768_PUBLIC_KEY_BYTES) {
    throw new Error(
      `ML-KEM public key must be ${MLKEM768_PUBLIC_KEY_BYTES} bytes, got ${readerMlkemPublicKey.length}`,
    );
  }

  const encapsulated = modules.mlKem.encapsulate(readerMlkemPublicKey);
  if (encapsulated.cipherText.length !== MLKEM768_CIPHERTEXT_BYTES) {
    throw new Error(`unexpected ML-KEM ciphertext length: ${encapsulated.cipherText.length}`);
  }

  const wrapKey = await deriveHybridWrapKey({
    sharedX25519: params.sharedX25519,
    sharedMlkem: encapsulated.sharedSecret,
    mlkemCiphertext: encapsulated.cipherText,
    wrapContext: params.wrapContext,
    readerDid: params.readerDid,
  });
  const nonce = new Uint8Array(randomBytes(XCHACHA_NONCE_BYTES));
  const ciphertext = modules.chacha
    .xchacha20poly1305(toBytes(wrapKey), nonce)
    .encrypt(toBytes(params.dek));

  const wire = Buffer.concat([
    Buffer.from([HYBRID_KEM_WRAP_VERSION]),
    Buffer.from(nonce),
    Buffer.from(encapsulated.cipherText),
    Buffer.from(ciphertext),
  ]);
  return toHex(wire);
}

export async function unwrapDekHybridWithReaderSeed(params: {
  wrappedDekHex: string;
  sharedX25519: Uint8Array;
  readerMlkemSeedHex: string;
  wrapContext: string;
  readerDid: string;
}): Promise<Buffer> {
  const modules = await loadNobleModules();
  const wire = fromHex(params.wrappedDekHex);
  const minimumLength = 1 + XCHACHA_NONCE_BYTES + MLKEM768_CIPHERTEXT_BYTES + 16;
  if (wire.length < minimumLength) {
    throw new Error(
      `hybrid wrapped DEK is too short: expected at least ${minimumLength} bytes, got ${wire.length}`,
    );
  }
  if (wire[0] !== HYBRID_KEM_WRAP_VERSION) {
    throw new Error(`unsupported hybrid wrapped DEK version: ${wire[0]}`);
  }
  const mlkemSeed = fromHex(params.readerMlkemSeedHex);
  if (mlkemSeed.length !== MLKEM768_SEED_BYTES) {
    throw new Error(
      `ML-KEM seed must be ${MLKEM768_SEED_BYTES} bytes, got ${mlkemSeed.length}`,
    );
  }

  const nonce = wire.slice(1, 1 + XCHACHA_NONCE_BYTES);
  const ciphertextStart = 1 + XCHACHA_NONCE_BYTES;
  const ciphertextEnd = ciphertextStart + MLKEM768_CIPHERTEXT_BYTES;
  const mlkemCiphertext = wire.slice(ciphertextStart, ciphertextEnd);
  const ciphertext = wire.slice(ciphertextEnd);

  const keypair = modules.mlKem.keygen(mlkemSeed);
  const sharedMlkem = modules.mlKem.decapsulate(mlkemCiphertext, keypair.secretKey);
  const wrapKey = await deriveHybridWrapKey({
    sharedX25519: params.sharedX25519,
    sharedMlkem: toBytes(sharedMlkem),
    mlkemCiphertext,
    wrapContext: params.wrapContext,
    readerDid: params.readerDid,
  });
  const dek = modules.chacha
    .xchacha20poly1305(toBytes(wrapKey), nonce)
    .decrypt(ciphertext);
  if (dek.length !== DEK_BYTES) {
    throw new Error(`invalid DEK length after hybrid unwrap: expected ${DEK_BYTES} bytes, got ${dek.length}`);
  }
  return Buffer.from(dek);
}

export async function encryptPayloadXChaCha(
  dek: Uint8Array,
  plaintext: Uint8Array,
): Promise<{ nonceHex: string; ciphertextHex: string }> {
  const modules = await loadNobleModules();
  const nonce = new Uint8Array(randomBytes(XCHACHA_NONCE_BYTES));
  const ciphertext = modules.chacha
    .xchacha20poly1305(toBytes(dek), nonce)
    .encrypt(toBytes(plaintext));
  return { nonceHex: toHex(nonce), ciphertextHex: toHex(ciphertext) };
}

export async function decryptPayloadXChaCha(
  dek: Uint8Array,
  nonceHex: string,
  ciphertextHex: string,
): Promise<Buffer | null> {
  const modules = await loadNobleModules();
  const nonce = fromHex(nonceHex);
  if (nonce.length !== XCHACHA_NONCE_BYTES) {
    return null;
  }
  try {
    return Buffer.from(
      modules.chacha.xchacha20poly1305(toBytes(dek), nonce).decrypt(fromHex(ciphertextHex)),
    );
  } catch {
    return null;
  }
}
