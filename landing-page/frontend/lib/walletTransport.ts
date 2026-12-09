'use client';

import { linkRequest, type CitizenLinkSession } from './citizenLink';

export type WalletTransportKind = 'extension' | 'mobile-link';

export type StoredTransport =
  | { kind: 'extension' }
  | {
      kind: 'mobile-link';
      sessionId: string;
      relayUrl: string;
      dappToken: string;
      expiresAt: string;
    };

const TRANSPORT_KEY = 'citizen.wallet.transport';

type ExtensionProvider = {
  request: (args: { method: string; params?: unknown[] }) => Promise<unknown>;
};

function detectExtension(): ExtensionProvider | null {
  if (typeof window === 'undefined') return null;
  const candidate = window as typeof window & {
    citizen?: ExtensionProvider;
    ctzn?: ExtensionProvider;
  };
  return candidate.citizen ?? candidate.ctzn ?? null;
}

export function loadTransport(): StoredTransport | null {
  if (typeof window === 'undefined') return null;
  const raw = window.localStorage.getItem(TRANSPORT_KEY);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as StoredTransport;
    if (parsed.kind === 'extension') return parsed;
    if (parsed.kind === 'mobile-link') {
      if (!parsed.sessionId || !parsed.relayUrl || !parsed.dappToken) return null;
      if (parsed.expiresAt && Date.parse(parsed.expiresAt) <= Date.now()) {
        window.localStorage.removeItem(TRANSPORT_KEY);
        return null;
      }
      return parsed;
    }
  } catch {
    window.localStorage.removeItem(TRANSPORT_KEY);
  }
  return null;
}

export function saveTransport(transport: StoredTransport): void {
  if (typeof window === 'undefined') return;
  window.localStorage.setItem(TRANSPORT_KEY, JSON.stringify(transport));
}

export function clearTransport(): void {
  if (typeof window === 'undefined') return;
  window.localStorage.removeItem(TRANSPORT_KEY);
}

export class WalletTransportError extends Error {}

export async function requestWallet(method: string, params: unknown[] = []): Promise<unknown> {
  const transport = loadTransport();
  if (!transport) {
    throw new WalletTransportError(
      'No wallet transport is active. Connect a wallet from the onboarding header first.',
    );
  }

  if (transport.kind === 'extension') {
    const provider = detectExtension();
    if (!provider) {
      throw new WalletTransportError(
        'This session was started with the browser extension, but it is not available. Reconnect your wallet.',
      );
    }
    return provider.request({ method, params });
  }

  const session: CitizenLinkSession = {
    sessionId: transport.sessionId,
    pairingUrl: '',
    dappToken: transport.dappToken,
    baseUrl: transport.relayUrl,
  };
  try {
    return await linkRequest(session, method, params);
  } catch (error) {
    const message = error instanceof Error ? error.message : 'Citizen Link request failed.';
    if (/expired|disconnected|unknown link session/i.test(message)) {
      clearTransport();
      throw new WalletTransportError(
        `${message} Pair the mobile wallet again from the onboarding header.`,
      );
    }
    throw error instanceof WalletTransportError ? error : new WalletTransportError(message);
  }
}

export function transportKind(): WalletTransportKind | null {
  return loadTransport()?.kind ?? null;
}
