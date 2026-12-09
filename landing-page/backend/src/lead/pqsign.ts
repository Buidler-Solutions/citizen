export const HYBRID_SIGNATURE_SCHEME_LABEL = 'hybrid-ed25519-mldsa65';

/** Ledger entry domain; must match `citizen_crypto::ENTRY_SIGNING_DOMAIN_V2`. */
export const ENTRY_SIGNING_DOMAIN_V2 = 'citizen.entry.v2';

export const ED25519_PUBLIC_KEY_BYTES = 32;
export const MLDSA65_PUBLIC_KEY_BYTES = 1952;
export const MLDSA65_SEED_BYTES = 32;

type MlDsaModule = {
  keygen(seed: Uint8Array): { publicKey: Uint8Array; secretKey: Uint8Array };
  sign(
    message: Uint8Array,
    secretKey: Uint8Array,
    opts: { extraEntropy: false },
  ): Uint8Array;
  verify(
    signature: Uint8Array,
    message: Uint8Array,
    publicKey: Uint8Array,
  ): boolean;
};

const dynamicImport = new Function('specifier', 'return import(specifier)') as (
  specifier: string,
) => Promise<unknown>;

let mldsaModule: Promise<MlDsaModule> | null = null;

function loadMlDsa(): Promise<MlDsaModule> {
  mldsaModule ??= dynamicImport('@noble/post-quantum/ml-dsa.js').then(
    (mod) => (mod as { ml_dsa65: MlDsaModule }).ml_dsa65,
  );
  return mldsaModule;
}

type MlDsaKeyring = { publicKey: Uint8Array; secretKey: Uint8Array };

const keyringCache = new Map<string, MlDsaKeyring>();

/**
 * Derives (and caches) the ML-DSA-65 keypair for a seed. FIPS 204 seed
 * expansion is deterministic, so the same seed always yields the same key.
 */
export async function mlDsaKeyringFromSeed(seedHex: string): Promise<MlDsaKeyring> {
  const normalized = seedHex.trim().toLowerCase();
  const cached = keyringCache.get(normalized);
  if (cached) {
    return cached;
  }
  const seed = Buffer.from(normalized, 'hex');
  if (seed.length !== MLDSA65_SEED_BYTES) {
    throw new Error(
      `ML-DSA-65 seed must be ${MLDSA65_SEED_BYTES} bytes of hex, got ${seed.length}`,
    );
  }
  const mlDsa = await loadMlDsa();
  const keyring = mlDsa.keygen(new Uint8Array(seed));
  keyringCache.set(normalized, keyring);
  return keyring;
}

/** Concatenated Ed25519 plus ML-DSA-65 public key, as the hybrid DID encodes it. */
export async function hybridPublicKeyHex(
  ed25519PublicKeyHex: string,
  mldsaSeedHex: string,
): Promise<string> {
  const ed25519 = Buffer.from(ed25519PublicKeyHex.trim().toLowerCase(), 'hex');
  if (ed25519.length !== ED25519_PUBLIC_KEY_BYTES) {
    throw new Error(`ed25519 public key must be ${ED25519_PUBLIC_KEY_BYTES} bytes`);
  }
  const { publicKey } = await mlDsaKeyringFromSeed(mldsaSeedHex);
  if (publicKey.length !== MLDSA65_PUBLIC_KEY_BYTES) {
    throw new Error(`ML-DSA-65 public key must be ${MLDSA65_PUBLIC_KEY_BYTES} bytes`);
  }
  return Buffer.concat([ed25519, Buffer.from(publicKey)]).toString('hex');
}

export async function hybridDid(
  ed25519PublicKeyHex: string,
  mldsaSeedHex: string,
): Promise<string> {
  return `did:key:${HYBRID_SIGNATURE_SCHEME_LABEL}:${await hybridPublicKeyHex(
    ed25519PublicKeyHex,
    mldsaSeedHex,
  )}`;
}

/**
 * Signs `domain || 0x00 || label || 0x00 || message` with Ed25519 and
 * ML-DSA-65 and returns the labelled wire format
 * `hybrid-ed25519-mldsa65:<hex(ed25519(64) || mldsa(3309))>`.
 */
export async function signHybrid(
  domain: string,
  message: Buffer,
  ed25519Sign: (preimage: Buffer) => Buffer,
  mldsaSeedHex: string,
): Promise<string> {
  const preimage = Buffer.concat([
    Buffer.from(domain, 'utf8'),
    Buffer.from([0]),
    Buffer.from(HYBRID_SIGNATURE_SCHEME_LABEL, 'utf8'),
    Buffer.from([0]),
    message,
  ]);
  const ed25519Signature = ed25519Sign(preimage);
  if (ed25519Signature.length !== 64) {
    throw new Error(`ed25519 signature must be 64 bytes, got ${ed25519Signature.length}`);
  }
  const mlDsa = await loadMlDsa();
  const { secretKey } = await mlDsaKeyringFromSeed(mldsaSeedHex);
  const mldsaSignature = mlDsa.sign(new Uint8Array(preimage), secretKey, {
    extraEntropy: false,
  });
  return `${HYBRID_SIGNATURE_SCHEME_LABEL}:${Buffer.concat([
    ed25519Signature,
    Buffer.from(mldsaSignature),
  ]).toString('hex')}`;
}
