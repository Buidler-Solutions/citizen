import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  HYBRID_SIGNATURE_BYTES,
  HYBRID_SIGNATURE_SCHEME_LABEL,
  generateHybridKeyring,
  hybridKeyringFromSeeds,
  hybridPublicKeys,
  signHybrid,
  verifyHybrid,
} from './pqsign';

function loadVector() {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const fixturePath = path.resolve(
    testDir,
    '../../../citizen-protocol/docs/test-vectors/pq/sig_hybrid.json',
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8'));
}

describe('pqsign hybrid signatures', () => {
  it('verifies the Rust hybrid signature vector', () => {
    const document = loadVector();
    const vector = document.vectors[0];
    const keyring = hybridKeyringFromSeeds({
      ed25519SeedHex: vector.ed25519_seed_hex,
      mldsaSeedHex: vector.mldsa_seed_hex,
    });
    const publicKeys = hybridPublicKeys(keyring);

    expect(publicKeys.ed25519PublicKeyHex).toBe(vector.expected_ed25519_public_key_hex);
    expect(publicKeys.mldsaPublicKeyHex).toBe(vector.expected_mldsa_public_key_hex);
    expect(publicKeys.did).toBe(vector.expected_did);

    verifyHybrid({
      publicKeys,
      domain: document.domain,
      message: vector.message_utf8,
      signature: vector.expected_signature,
    });
  });

  it('round-trips hedged signatures and rejects tampering', () => {
    const keyring = generateHybridKeyring();
    const publicKeys = hybridPublicKeys(keyring);
    const domain = 'citizen.entry.v2';
    const message = 'browser-hybrid-signature';

    const signature = signHybrid({ keyring, domain, message });
    expect(signature.startsWith(`${HYBRID_SIGNATURE_SCHEME_LABEL}:`)).toBe(true);
    expect(signature.length).toBe(
      HYBRID_SIGNATURE_SCHEME_LABEL.length + 1 + HYBRID_SIGNATURE_BYTES * 2,
    );

    verifyHybrid({ publicKeys, domain, message, signature });

    expect(() =>
      verifyHybrid({ publicKeys, domain, message: `${message}-tampered`, signature }),
    ).toThrow();
    expect(() =>
      verifyHybrid({ publicKeys, domain: 'citizen.vote.v1', message, signature }),
    ).toThrow();
  });
});
