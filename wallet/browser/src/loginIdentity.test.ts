import { describe, expect, it } from 'vitest';

import {
  LOGIN_HYBRID_DOMAIN,
  deriveLoginMldsaSeed,
  hybridLoginIdentity,
  signHybridLogin,
} from './loginIdentity';
import { hybridKeyringFromSeeds, verifyHybrid } from './pqsign';

const WALLET_SECRET = new Uint8Array(32).fill(7);

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

describe('extension hybrid login identity', () => {
  it('derives a stable ML-DSA seed from the wallet secret', () => {
    const first = deriveLoginMldsaSeed(WALLET_SECRET);
    const second = deriveLoginMldsaSeed(WALLET_SECRET);
    expect(first.length).toBe(32);
    expect(toHex(first)).toBe(toHex(second));

    const other = deriveLoginMldsaSeed(new Uint8Array(32).fill(8));
    expect(toHex(other)).not.toBe(toHex(first));
  });

  it('keeps the address on the Ed25519 half of the hybrid key', () => {
    const identity = hybridLoginIdentity(WALLET_SECRET);
    expect(identity.publicKeyHex.length).toBe(3968);
    expect(identity.publicKeyHex.startsWith(identity.ed25519PublicKeyHex)).toBe(true);
  });

  it('signs a login challenge that the relay wire format verifies', () => {
    const signed = signHybridLogin(WALLET_SECRET, 'Citizen Wallet Login\nNonce: abcd');
    expect(signed.signature.startsWith('hybrid-ed25519-mldsa65:')).toBe(true);
    expect(signed.signature.length).toBe(6769);

    const keyring = hybridKeyringFromSeeds({
      ed25519SeedHex: toHex(WALLET_SECRET),
      mldsaSeedHex: toHex(deriveLoginMldsaSeed(WALLET_SECRET)),
    });
    verifyHybrid({
      publicKeys: {
        ed25519PublicKeyHex: signed.ed25519PublicKeyHex,
        mldsaPublicKeyHex: signed.publicKeyHex.slice(64),
      },
      domain: LOGIN_HYBRID_DOMAIN,
      message: 'Citizen Wallet Login\nNonce: abcd',
      signature: signed.signature,
    });
    expect(keyring.mldsaPublicKey.length).toBe(1952);
  });

  it('rejects a signature verified under a different domain', () => {
    const signed = signHybridLogin(WALLET_SECRET, 'message');
    expect(() =>
      verifyHybrid({
        publicKeys: {
          ed25519PublicKeyHex: signed.ed25519PublicKeyHex,
          mldsaPublicKeyHex: signed.publicKeyHex.slice(64),
        },
        domain: 'citizen.other.v1',
        message: 'message',
        signature: signed.signature,
      }),
    ).toThrow();
  });
});
