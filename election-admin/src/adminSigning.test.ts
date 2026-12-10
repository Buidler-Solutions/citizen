import { describe, expect, it, vi } from 'vitest';

import {
  ADMIN_SIGNING_DOMAIN,
  CLASSICAL_LOGIN_SCHEME,
  HYBRID_LOGIN_SCHEME,
  normalizeAdminSignature,
  signAdminMessage,
} from './adminSigning';

const CLASSICAL_HEX = 'ab'.repeat(64);
const HYBRID = `hybrid-ed25519-mldsa65:${'cd'.repeat(3373)}`;

describe('normalizeAdminSignature', () => {
  it('keeps a labelled hybrid signature untouched', () => {
    expect(normalizeAdminSignature(HYBRID, true)).toBe(HYBRID);
  });

  it('refuses a classical signature when a hybrid one was requested', () => {
    expect(() => normalizeAdminSignature(CLASSICAL_HEX, true)).toThrow(/non-hybrid/);
  });

  it('passes hex classical signatures through', () => {
    expect(normalizeAdminSignature(CLASSICAL_HEX.toUpperCase(), false)).toBe(CLASSICAL_HEX);
  });

  it('converts base64url classical signatures to hex', () => {
    const raw = Uint8Array.from({ length: 64 }, (_, index) => index);
    const base64url = Buffer.from(raw).toString('base64url');
    expect(normalizeAdminSignature(base64url, false)).toBe(
      Buffer.from(raw).toString('hex'),
    );
  });

  it('rejects empty and wrong-length signatures', () => {
    expect(() => normalizeAdminSignature('  ', false)).toThrow(/did not return/);
    expect(() => normalizeAdminSignature(Buffer.from('short').toString('base64url'), false)).toThrow(
      /expected 64/,
    );
  });
});

describe('signAdminMessage', () => {
  it('signs hybrid over the contract domain', async () => {
    const signChallenge = vi.fn(async () => HYBRID);
    const result = await signAdminMessage({ message: 'assign_admin:a:b:c', hybrid: true, signChallenge });
    expect(result).toBe(HYBRID);
    expect(signChallenge).toHaveBeenCalledWith('assign_admin:a:b:c', HYBRID_LOGIN_SCHEME, ADMIN_SIGNING_DOMAIN);
  });

  it('signs classical when the wallet published no hybrid key', async () => {
    const signChallenge = vi.fn(async () => Buffer.from('11'.repeat(64), 'hex').toString('base64url'));
    const result = await signAdminMessage({ message: 'revoke_admin:x', hybrid: false, signChallenge });
    expect(result).toBe('11'.repeat(64));
    expect(signChallenge).toHaveBeenCalledWith('revoke_admin:x', CLASSICAL_LOGIN_SCHEME, ADMIN_SIGNING_DOMAIN);
  });
});
