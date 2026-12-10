/**
 * Citizen Link client for the admin console.
 *
 * Mirrors the onboarding site integration: the console creates a relay
 * session, renders the pairing URL as a QR code, and then issues wallet
 * requests over the same session once the mobile wallet approves.
 */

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

const CONFIGURED_RELAY_URL: string | undefined =
  (import.meta.env.VITE_CITIZEN_LINK_RELAY_URL as string | undefined) ??
  (import.meta.env.VITE_WALLET_AUTH_API_URL as string | undefined);

// On a LAN origin (phone opening the console over WiFi) a loopback relay URL
// would resolve to the phone itself, so the page host is used with the wallet
// auth port instead.
const RELAY_URL: string = (() => {
  const configured = CONFIGURED_RELAY_URL?.replace(/\/+$/, "");
  if (typeof window === "undefined" || !window.location.hostname) {
    return configured ?? 'http://127.0.0.1:4499';
  }
  const hostname = window.location.hostname;
  const pageIsLoopback =
    hostname === 'localhost' || hostname === '127.0.0.1' || hostname === '[::1]';
  if (!configured) return `http://${hostname}:4499`;
  if (pageIsLoopback) return configured;
  try {
    const url = new URL(configured);
    const targetIsLoopback =
      url.hostname === 'localhost' || url.hostname === '127.0.0.1' || url.hostname === '[::1]';
    if (targetIsLoopback) return `http://${hostname}:4499`;
    return configured;
  } catch {
    return `http://${hostname}:4499`;
  }
})();

export function walletAuthBaseUrl(): string {
  return RELAY_URL;
}

/**
 * Returns the account the wallet published for this pairing. The hybrid login
 * public key is present only when the wallet can sign post-quantum logins.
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
        name: 'Citizen Election Admin',
        url: `${window.location.origin}/admin`,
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
    const body = await createResponse.text();
    throw new Error(`Link request failed with status ${createResponse.status}: ${body}`);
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
