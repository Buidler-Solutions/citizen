import { sha256 } from '@noble/hashes/sha2.js';

export type LoginScheme = 'citizen_ed25519' | 'citizen_hybrid_ed25519_mldsa65';

export type HybridLoginKey = {
  publicKeyHex: string;
  ed25519PublicKeyHex: string;
};

export type WalletLoginResult = {
  token: string;
  scheme: LoginScheme;
  address: string;
  /** Present when a post-quantum key was offered but could not be used. */
  classicalReason: string | null;
};

const HYBRID_SCHEME: LoginScheme = 'citizen_hybrid_ed25519_mldsa65';
const CLASSICAL_SCHEME: LoginScheme = 'citizen_ed25519';

export function sha256Hex(bytes: Uint8Array): string {
  // crypto.subtle is missing when the console is opened over plain HTTP on a
  // LAN address, so hashing must not depend on it.
  const digest: Uint8Array = sha256(bytes);
  return Array.from(digest)
    .map((byte: number) => byte.toString(16).padStart(2, '0'))
    .join('');
}

export function normalizeSignerPublicKey(value: string | undefined): string | null {
  const normalized = (value ?? '').trim().toLowerCase().replace(/^did:key:ed25519:/, '');
  return /^[a-f0-9]{64}$/.test(normalized) ? normalized : null;
}

export function deriveCitizenAddress(verifyingKeyHex: string): string {
  const normalized = verifyingKeyHex.trim().toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(normalized)) {
    throw new Error('Signer verifying key must be 32 bytes of hex.');
  }
  const bytes = new Uint8Array(
    normalized.match(/.{1,2}/g)?.map((pair) => Number.parseInt(pair, 16)) ?? [],
  );
  return `ctzn:${sha256Hex(bytes).slice(0, 40)}`;
}

export function normalizeHybridLoginKey(value: string | null | undefined): HybridLoginKey | null {
  const normalized = (value ?? '').trim().toLowerCase();
  if (!/^[a-f0-9]{3968}$/.test(normalized)) return null;
  return {
    publicKeyHex: normalized,
    ed25519PublicKeyHex: normalized.slice(0, 64),
  };
}

/**
 * Logs the console into the wallet auth relay with the strongest scheme the
 * wallet can produce. The returned token proves the wallet controls the account
 * key, and the scheme records whether a quantum computer could have forged it.
 */
export async function authenticateWithWallet({
  relayBaseUrl,
  domain,
  uri,
  signerDid,
  verifyingKey,
  loginPublicKeyHex,
  loginPublicKeyUnavailable,
  signChallenge,
}: {
  relayBaseUrl: string;
  domain: string;
  uri: string;
  signerDid: string;
  verifyingKey: string;
  loginPublicKeyHex?: string | null;
  loginPublicKeyUnavailable?: string | null;
  signChallenge: (message: string, scheme: LoginScheme) => Promise<string>;
}): Promise<WalletLoginResult> {
  const publicKey = normalizeSignerPublicKey(verifyingKey);
  if (!publicKey) {
    throw new Error('Wallet returned an invalid Ed25519 public key.');
  }
  const address = deriveCitizenAddress(publicKey);

  const hybridKey = normalizeHybridLoginKey(loginPublicKeyHex);
  const hybridKeyMismatch = hybridKey !== null && hybridKey.ed25519PublicKeyHex !== publicKey;
  const useHybrid = hybridKey !== null && !hybridKeyMismatch;
  const scheme: LoginScheme = useHybrid ? HYBRID_SCHEME : CLASSICAL_SCHEME;
  const challengePublicKey = useHybrid ? hybridKey.publicKeyHex : publicKey;
  const classicalReason = useHybrid
    ? null
    : hybridKeyMismatch
      ? 'the wallet offered a post-quantum key that does not match its account key'
      : loginPublicKeyUnavailable
        ? `the wallet could not prepare a post-quantum key (${loginPublicKeyUnavailable})`
        : 'this wallet did not offer a post-quantum key';

  const challengeResponse = await fetch(`${relayBaseUrl}/auth/challenge`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      address,
      domain,
      uri,
      chainId: 3096,
      scheme,
      publicKey: challengePublicKey,
    }),
  });
  if (!challengeResponse.ok) {
    throw new Error(
      `Login challenge failed with status ${challengeResponse.status}: ${await challengeResponse.text()}`,
    );
  }
  const challenge = (await challengeResponse.json()) as {
    challengeId?: string;
    message?: string;
  };
  if (!challenge.challengeId || !challenge.message) {
    throw new Error('Wallet auth relay returned an incomplete challenge.');
  }

  const signature = await signChallenge(challenge.message, scheme);
  if (!signature) {
    throw new Error('Wallet returned no login signature.');
  }

  const verifyResponse = await fetch(`${relayBaseUrl}/auth/verify`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      challengeId: challenge.challengeId,
      address,
      signature,
      scheme,
      publicKey: challengePublicKey,
      signer: signerDid,
    }),
  });
  if (!verifyResponse.ok) {
    throw new Error(
      `Login verification failed with status ${verifyResponse.status}: ${await verifyResponse.text()}`,
    );
  }
  const verified = (await verifyResponse.json()) as { token?: string };
  const token = typeof verified.token === 'string' ? verified.token.trim() : '';
  if (!token) {
    throw new Error('Wallet auth relay returned no session token.');
  }

  return { token, scheme, address, classicalReason };
}
