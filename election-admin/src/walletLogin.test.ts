import { ed25519 } from '@noble/curves/ed25519.js';
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  authenticateWithWallet,
  deriveCitizenAddress,
  normalizeHybridLoginKey,
  normalizeSignerPublicKey,
} from './walletLogin';

const ED25519_SEED = new Uint8Array(32).fill(5);
const ED25519_PUBLIC_KEY = Buffer.from(ed25519.getPublicKey(ED25519_SEED)).toString('hex');
const MLDSA_PUBLIC_KEY = Buffer.from(
  ml_dsa65.keygen(new Uint8Array(32).fill(6)).publicKey,
).toString('hex');
const HYBRID_PUBLIC_KEY = `${ED25519_PUBLIC_KEY}${MLDSA_PUBLIC_KEY}`;

type FetchCall = { url: string; body: Record<string, unknown> };

function stubRelay(overrides: { challengeStatus?: number; verifyStatus?: number } = {}) {
  const calls: FetchCall[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input.toString();
    const body = init?.body ? (JSON.parse(init.body as string) as Record<string, unknown>) : {};
    calls.push({ url, body });
    if (url.endsWith('/auth/challenge')) {
      const status = overrides.challengeStatus ?? 200;
      return new Response(
        status === 200
          ? JSON.stringify({ challengeId: 'challenge-1', message: 'Citizen Wallet Login' })
          : JSON.stringify({ error: 'nope' }),
        { status },
      );
    }
    if (url.endsWith('/auth/verify')) {
      const status = overrides.verifyStatus ?? 200;
      return new Response(
        status === 200 ? JSON.stringify({ token: 'session-token' }) : JSON.stringify({ error: 'nope' }),
        { status },
      );
    }
    return new Response('{}', { status: 404 });
  });
  vi.stubGlobal('fetch', fetchMock);
  return calls;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('wallet login helpers', () => {
  it('derives the ctzn address from the Ed25519 half', () => {
    const address = deriveCitizenAddress(ED25519_PUBLIC_KEY);
    expect(address).toMatch(/^ctzn:[a-f0-9]{40}$/);
    const stripped = normalizeSignerPublicKey(`did:key:ed25519:${ED25519_PUBLIC_KEY}`);
    expect(stripped).toBe(ED25519_PUBLIC_KEY);
    expect(deriveCitizenAddress(stripped as string)).toBe(address);
  });

  it('normalizes hybrid keys and rejects the wrong length', () => {
    expect(normalizeHybridLoginKey(HYBRID_PUBLIC_KEY)?.ed25519PublicKeyHex).toBe(ED25519_PUBLIC_KEY);
    expect(normalizeHybridLoginKey('abcd')).toBeNull();
    expect(normalizeSignerPublicKey(`did:key:ed25519:${ED25519_PUBLIC_KEY}`)).toBe(ED25519_PUBLIC_KEY);
  });
});

describe('authenticateWithWallet', () => {
  it('uses the hybrid scheme when the wallet published a matching key', async () => {
    const calls = stubRelay();
    const signChallenge = vi.fn(async () => 'hybrid-ed25519-mldsa65:deadbeef');

    const result = await authenticateWithWallet({
      relayBaseUrl: 'http://relay.test:4499',
      domain: 'console.test',
      uri: 'http://console.test/admin',
      signerDid: `did:key:ed25519:${ED25519_PUBLIC_KEY}`,
      verifyingKey: ED25519_PUBLIC_KEY,
      loginPublicKeyHex: HYBRID_PUBLIC_KEY,
      signChallenge,
    });

    expect(result.scheme).toBe('citizen_hybrid_ed25519_mldsa65');
    expect(result.classicalReason).toBeNull();
    expect(result.token).toBe('session-token');
    expect(signChallenge).toHaveBeenCalledWith('Citizen Wallet Login', 'citizen_hybrid_ed25519_mldsa65');
    const challenge = calls.find((call) => call.url.endsWith('/auth/challenge'));
    expect(challenge?.body.scheme).toBe('citizen_hybrid_ed25519_mldsa65');
    expect(challenge?.body.publicKey).toBe(HYBRID_PUBLIC_KEY);
  });

  it('falls back to classical and says why when no key was published', async () => {
    stubRelay();
    const signChallenge = vi.fn(async () => 'base64url-signature');

    const result = await authenticateWithWallet({
      relayBaseUrl: 'http://relay.test:4499',
      domain: 'console.test',
      uri: 'http://console.test/admin',
      signerDid: `did:key:ed25519:${ED25519_PUBLIC_KEY}`,
      verifyingKey: ED25519_PUBLIC_KEY,
      loginPublicKeyHex: null,
      signChallenge,
    });

    expect(result.scheme).toBe('citizen_ed25519');
    expect(result.classicalReason).toContain('did not offer a post-quantum key');
    expect(signChallenge).toHaveBeenCalledWith('Citizen Wallet Login', 'citizen_ed25519');
  });

  it('reports a mismatch when the hybrid key belongs to another account', async () => {
    stubRelay();
    const otherKey = Buffer.from(ed25519.getPublicKey(new Uint8Array(32).fill(9))).toString('hex');
    const mismatched = `${otherKey}${MLDSA_PUBLIC_KEY}`;

    const result = await authenticateWithWallet({
      relayBaseUrl: 'http://relay.test:4499',
      domain: 'console.test',
      uri: 'http://console.test/admin',
      signerDid: `did:key:ed25519:${ED25519_PUBLIC_KEY}`,
      verifyingKey: ED25519_PUBLIC_KEY,
      loginPublicKeyHex: mismatched,
      signChallenge: async () => 'signature',
    });

    expect(result.scheme).toBe('citizen_ed25519');
    expect(result.classicalReason).toContain('does not match its account key');
  });

  it('surfaces a relay rejection instead of pretending to be logged in', async () => {
    stubRelay({ verifyStatus: 403 });
    await expect(
      authenticateWithWallet({
        relayBaseUrl: 'http://relay.test:4499',
        domain: 'console.test',
        uri: 'http://console.test/admin',
        signerDid: `did:key:ed25519:${ED25519_PUBLIC_KEY}`,
        verifyingKey: ED25519_PUBLIC_KEY,
        loginPublicKeyHex: HYBRID_PUBLIC_KEY,
        signChallenge: async () => 'signature',
      }),
    ).rejects.toThrow(/Login verification failed with status 403/);
  });
});
