import { hkdf } from '@noble/hashes/hkdf.js';
import { sha256 } from '@noble/hashes/sha2.js';

import { hybridKeyringFromSeeds, hybridPublicKeys, signHybrid } from './pqsign';

// Post-quantum login identity for the browser extension. The ML-DSA-65 seed is
// derived from the same wallet secret as the Ed25519 key, so the account
// address (derived from the Ed25519 half) is unchanged while the login gains a
// signature a quantum computer cannot forge.
export const LOGIN_MLDSA_SEED_INFO = 'citizen.wallet.login.mldsa.v1';
export const LOGIN_MLDSA_SEED_BYTES = 32;
export const LOGIN_HYBRID_DOMAIN = 'citizen.login.v1';
export const HYBRID_LOGIN_SCHEME = 'citizen_hybrid_ed25519_mldsa65';

const TEXT_ENCODER = new TextEncoder();

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

export function deriveLoginMldsaSeed(walletSecret: Uint8Array): Uint8Array {
  if (walletSecret.length !== 32) {
    throw new Error(`wallet secret must be 32 bytes, got ${walletSecret.length}`);
  }
  return hkdf(
    sha256,
    walletSecret,
    undefined,
    TEXT_ENCODER.encode(LOGIN_MLDSA_SEED_INFO),
    LOGIN_MLDSA_SEED_BYTES
  );
}

export function hybridLoginIdentity(walletSecret: Uint8Array): {
  keyring: ReturnType<typeof hybridKeyringFromSeeds>;
  publicKeyHex: string;
  ed25519PublicKeyHex: string;
} {
  const keyring = hybridKeyringFromSeeds({
    ed25519SeedHex: toHex(walletSecret),
    mldsaSeedHex: toHex(deriveLoginMldsaSeed(walletSecret))
  });
  const publicKeys = hybridPublicKeys(keyring);
  return {
    keyring,
    publicKeyHex: publicKeys.publicKeyHex,
    ed25519PublicKeyHex: publicKeys.ed25519PublicKeyHex
  };
}

export function signHybridLogin(
  walletSecret: Uint8Array,
  message: string,
  domain: string = LOGIN_HYBRID_DOMAIN
): {
  signature: string;
  publicKeyHex: string;
  ed25519PublicKeyHex: string;
} {
  const identity = hybridLoginIdentity(walletSecret);
  const signature = signHybrid({
    keyring: identity.keyring,
    domain,
    message
  });
  return {
    signature,
    publicKeyHex: identity.publicKeyHex,
    ed25519PublicKeyHex: identity.ed25519PublicKeyHex
  };
}
