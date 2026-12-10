'use client';

type LinkCreateResponse = {
  sessionId: string;
  pairingUrl: string;
  dappToken: string;
  expiresAt: string;
};

type LinkStatusResponse = {
  status: 'waiting' | 'active' | 'disconnected';
  account?: {
    address: string;
    did: string;
    publicKey?: string;
    loginPublicKeyHex?: string | null;
    loginPublicKeyUnavailable?: string | null;
  } | null;
};

type LinkRequestResult = {
  status: 'pending' | 'completed' | 'error' | 'expired';
  result?: unknown;
  error?: string;
};

export type CitizenLinkSession = {
  sessionId: string;
  pairingUrl: string;
  dappToken: string;
  baseUrl: string;
  expiresAt?: string;
};

const RELAY_URL =
  process.env.NEXT_PUBLIC_CITIZEN_LINK_RELAY_URL
  ?? process.env.NEXT_PUBLIC_WALLET_AUTH_API_URL
  ?? 'http://127.0.0.1:4499';

export const LINK_METHODS = [
  'ctzn_getCitizenSigner',
  'ctzn_signAuthChallenge',
  'ctzn_signCitizenTx',
  'ctzn_getEncryptionPublicKey',
  'ctzn_getKeyMaterial',
  'ctzn_decryptTransaction',
  'ctzn_confirmCitizenTxSubmission',
];

export async function createLinkSession(): Promise<CitizenLinkSession> {
  const response = await fetch(`${RELAY_URL}/link/sessions`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      dapp: {
        name: 'Citizen Onboarding',
        url: `${window.location.origin}/onboarding`,
      },
      methods: LINK_METHODS,
    }),
  });
  if (!response.ok) {
    throw new Error(`Citizen Link session failed with status ${response.status}.`);
  }
  const body = (await response.json()) as LinkCreateResponse;
  return {
    sessionId: body.sessionId,
    pairingUrl: body.pairingUrl,
    dappToken: body.dappToken,
    baseUrl: RELAY_URL,
    expiresAt: body.expiresAt,
  };
}

export async function waitForLinkSession(
  session: CitizenLinkSession,
  timeoutMs: number,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const response = await fetch(`${session.baseUrl}/link/sessions/${session.sessionId}`, {
      headers: { authorization: `Bearer ${session.dappToken}` },
    });
    if (response.ok) {
      const body = (await response.json()) as LinkStatusResponse;
      if (body.status === 'active') return;
      if (body.status === 'disconnected') {
        throw new Error('The wallet disconnected the pairing session.');
      }
    }
    await new Promise((resolve) => setTimeout(resolve, 1500));
  }
  throw new Error('Timed out waiting for the mobile wallet to pair.');
}

/**
 * Returns the account the wallet published for this pairing. The hybrid login
 * public key is present only for wallets that can sign post-quantum logins.
 */
export async function fetchLinkAccount(session: CitizenLinkSession): Promise<{
  address: string;
  did: string;
  publicKey?: string;
  loginPublicKeyHex: string | null;
  loginPublicKeyUnavailable: string | null;
} | null> {
  const response = await fetch(`${session.baseUrl}/link/sessions/${session.sessionId}`, {
    headers: { authorization: `Bearer ${session.dappToken}` },
  });
  if (!response.ok) return null;
  const body = (await response.json()) as LinkStatusResponse;
  if (!body.account) return null;
  return {
    address: body.account.address,
    did: body.account.did,
    publicKey: body.account.publicKey,
    loginPublicKeyHex: body.account.loginPublicKeyHex ?? null,
    loginPublicKeyUnavailable: body.account.loginPublicKeyUnavailable ?? null,
  };
}

export async function linkRequest(
  session: CitizenLinkSession,
  method: string,
  params: unknown[],
): Promise<unknown> {
  const createResponse = await fetch(`${session.baseUrl}/link/sessions/${session.sessionId}/requests`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      authorization: `Bearer ${session.dappToken}`,
    },
    body: JSON.stringify({ method, params }),
  });
  if (!createResponse.ok) {
    throw new Error(`Link request failed with status ${createResponse.status}.`);
  }
  const { requestId } = (await createResponse.json()) as { requestId: string };

  const resultResponse = await fetch(
    `${session.baseUrl}/link/sessions/${session.sessionId}/requests/${requestId}?wait=25`,
    { headers: { authorization: `Bearer ${session.dappToken}` } },
  );
  if (!resultResponse.ok) {
    throw new Error(`Link request poll failed with status ${resultResponse.status}.`);
  }
  const result = (await resultResponse.json()) as LinkRequestResult;
  if (result.status === 'completed') {
    return result.result ?? null;
  }
  if (result.status === 'pending') {
    throw new Error('The wallet did not respond in time. Approve the request in the mobile app and retry.');
  }
  throw new Error(result.error ?? `Link request ${result.status}.`);
}

export async function disconnectLinkSession(session: CitizenLinkSession): Promise<void> {
  try {
    await fetch(`${session.baseUrl}/link/sessions/${session.sessionId}/disconnect`, {
      method: 'POST',
      headers: { authorization: `Bearer ${session.dappToken}` },
    });
  } catch {
    // The relay expires abandoned sessions anyway.
  }
}
