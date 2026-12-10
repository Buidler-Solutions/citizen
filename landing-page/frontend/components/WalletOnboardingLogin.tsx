'use client';

import { useCallback, useEffect, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import QRCode from 'qrcode';

import {
  createLinkSession,
  disconnectLinkSession,
  fetchLinkAccount,
  linkRequest,
  waitForLinkSession,
  type CitizenLinkSession,
} from '../lib/citizenLink';
import {
  clearTransport,
  loadTransport,
  saveTransport,
} from '../lib/walletTransport';

type WalletProvider = {
  request: (args: { method: string; params?: unknown[] }) => Promise<unknown>;
};

type WalletAuthChallengeResponse = {
  challengeId: string;
  message: string;
  scheme?: string;
};

type WalletAuthVerifyResponse = {
  token?: string;
};

type CitizenSigner = {
  did?: string;
  verifyingKey?: string;
  algorithm?: string;
  loginPublicKeyHex?: string | null;
};

type CitizenChallengeSignature = {
  signature?: string;
  algorithm?: string;
};

type LoginScheme = 'citizen_ed25519' | 'citizen_hybrid_ed25519_mldsa65';

type WalletTransport = {
  label: string;
  getSigner: () => Promise<CitizenSigner>;
  signChallenge: (message: string, scheme?: LoginScheme) => Promise<string>;
  // Hybrid login public key (Ed25519 then ML-DSA-65), published by the wallet
  // when it supports post-quantum login.
  loginPublicKeyHex?: string | null;
  // Set when the wallet tried to publish that key and could not.
  loginPublicKeyUnavailable?: string | null;
  close?: () => Promise<void>;
};

const DID_KEY_PREFIX = 'did:key:ed25519:';
const AUTH_SESSION_KEY = 'citizen.wallet.auth.session';

const detectProvider = (): WalletProvider | null => {
  const candidate = (window as typeof window & { citizen?: WalletProvider; ctzn?: WalletProvider });
  return candidate.citizen ?? candidate.ctzn ?? null;
};

export function WalletOnboardingLogin() {
  const [walletPublicKey, setWalletPublicKey] = useState<string | null>(null);
  const [status, setStatus] = useState('Connect your wallet to continue onboarding.');
  const [busy, setBusy] = useState(false);
  const [chooserOpen, setChooserOpen] = useState(false);
  const [mobileStep, setMobileStep] = useState<'idle' | 'pairing' | 'approving'>('idle');
  const [mobileUri, setMobileUri] = useState<string | null>(null);
  const [mobileQr, setMobileQr] = useState<string | null>(null);
  const [mobileError, setMobileError] = useState<string | null>(null);

  const authApiUrl = useMemo(
    () => process.env.NEXT_PUBLIC_WALLET_AUTH_API_URL ?? 'http://127.0.0.1:4499',
    [],
  );

  const deriveCitizenAddress = useCallback(async (publicKeyHex: string) => {
    const normalized = publicKeyHex.trim().toLowerCase();
    if (!/^[a-f0-9]{64}$/.test(normalized)) {
      throw new Error('Wallet returned an invalid Ed25519 public key.');
    }
    const keyBytes = Uint8Array.from(
      normalized.match(/.{1,2}/g)?.map((pair) => Number.parseInt(pair, 16)) ?? [],
    );
    const digest = await crypto.subtle.digest('SHA-256', keyBytes);
    const digestHex = Array.from(new Uint8Array(digest))
      .map((byte) => byte.toString(16).padStart(2, '0'))
      .join('');
    return `ctzn:${digestHex.slice(0, 40)}`;
  }, []);

  const normalizeSignerPublicKey = useCallback((publicKeyValue: string | undefined): string => {
    const normalized = (publicKeyValue ?? '').trim().toLowerCase();
    const withoutDidPrefix = normalized.startsWith(DID_KEY_PREFIX)
      ? normalized.slice(DID_KEY_PREFIX.length)
      : normalized;
    if (!/^[a-f0-9]{64}$/.test(withoutDidPrefix)) {
      throw new Error('Wallet returned an invalid Ed25519 public key.');
    }
    return withoutDidPrefix;
  }, []);

  const normalizeHybridLoginKey = (
    value: string | null | undefined,
  ): { publicKeyHex: string; ed25519PublicKeyHex: string } | null => {
    const normalized = (value ?? '').trim().toLowerCase();
    if (!/^[a-f0-9]{3968}$/.test(normalized)) {
      return null;
    }
    return {
      publicKeyHex: normalized,
      ed25519PublicKeyHex: normalized.slice(0, 64),
    };
  };

  const formatWalletButtonLabel = useCallback((didKeyPublicKey: string | null): string => {
    if (!didKeyPublicKey) {
      return 'Connect Wallet';
    }

    const trimmed = didKeyPublicKey.trim();
    if (trimmed.length <= 28) {
      return trimmed;
    }

    return `${trimmed.slice(0, 14)}...${trimmed.slice(-7)}`;
  }, []);

  const syncWalletHandshakeState = useCallback(async () => {
    const token = window.localStorage.getItem(AUTH_SESSION_KEY);
    if (!token) {
      setWalletPublicKey(null);
      setStatus('Connect your wallet to continue onboarding.');
      return;
    }

    try {
      const response = await fetch(`${authApiUrl}/auth/session/verify`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ token }),
      });
      if (!response.ok) {
        window.localStorage.removeItem(AUTH_SESSION_KEY);
        setWalletPublicKey(null);
        setStatus('Wallet session expired. Connect your wallet to continue onboarding.');
        return;
      }
      const body = (await response.json()) as {
        session?: { wallet?: string; publicKey?: string };
      };
      const walletAddress = typeof body.session?.wallet === 'string' ? body.session.wallet : '';
      if (!walletAddress) {
        window.localStorage.removeItem(AUTH_SESSION_KEY);
        setWalletPublicKey(null);
        setStatus('Wallet session could not be verified. Connect your wallet to continue onboarding.');
        return;
      }
      const signerPublicKey = typeof body.session?.publicKey === 'string' ? body.session.publicKey : '';
      setWalletPublicKey(signerPublicKey ? `${DID_KEY_PREFIX}${signerPublicKey}` : walletAddress);
      setStatus(
        signerPublicKey
          ? `Wallet login active. Signer ${DID_KEY_PREFIX}${signerPublicKey.slice(0, 12)}… (derived login id ${walletAddress}).`
          : `Wallet login active (login id ${walletAddress}).`,
      );
    } catch {
      setWalletPublicKey(null);
      setStatus('Could not reach the wallet auth service to verify your session.');
    }
  }, [authApiUrl]);

  useEffect(() => {
    void syncWalletHandshakeState();
  }, [syncWalletHandshakeState]);

  const runAuthFlow = useCallback(async (transport: WalletTransport) => {
    const signerResult = await transport.getSigner();
    const signerDid = typeof signerResult?.did === 'string' ? signerResult.did.trim() : '';
    const signerPublicKey = normalizeSignerPublicKey(signerResult?.verifyingKey);
    if (!signerDid || !signerPublicKey) {
      throw new Error('Wallet did not return a protocol signer DID/public key.');
    }
    if (signerResult.algorithm && signerResult.algorithm.toLowerCase() !== 'ed25519') {
      throw new Error('Wallet signer algorithm must be Ed25519.');
    }
    const citizenAddress = await deriveCitizenAddress(signerPublicKey);
    setWalletPublicKey(`${DID_KEY_PREFIX}${signerPublicKey}`);

    // Prefer the hybrid login key when the wallet published one for this
    // session. Its Ed25519 half must be the account key, otherwise the relay
    // would reject the challenge anyway, so fall back to the classical scheme.
    const hybridKey = normalizeHybridLoginKey(
      transport.loginPublicKeyHex ?? signerResult?.loginPublicKeyHex,
    );
    const hybridKeyMismatch =
      hybridKey !== null && hybridKey.ed25519PublicKeyHex !== signerPublicKey;
    const useHybrid = hybridKey !== null && !hybridKeyMismatch;
    const scheme: LoginScheme = useHybrid
      ? 'citizen_hybrid_ed25519_mldsa65'
      : 'citizen_ed25519';
    const challengePublicKey = useHybrid ? hybridKey.publicKeyHex : signerPublicKey;
    const classicalReason = useHybrid
      ? ''
      : hybridKeyMismatch
        ? ' the wallet offered a post-quantum key that does not match its account key'
        : transport.loginPublicKeyUnavailable
          ? ` the wallet could not prepare a post-quantum key (${transport.loginPublicKeyUnavailable})`
          : transport.loginPublicKeyHex === undefined && !signerResult?.loginPublicKeyHex
            ? ' this wallet did not offer a post-quantum key'
            : '';

    const challengeResponse = await fetch(`${authApiUrl}/auth/challenge`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        address: citizenAddress,
        domain: window.location.host,
        uri: `${window.location.origin}/onboarding`,
        chainId: 3096,
        scheme,
        publicKey: challengePublicKey,
      }),
    });
    if (!challengeResponse.ok) {
      throw new Error(`Challenge request failed with status ${challengeResponse.status}.`);
    }
    const challenge = (await challengeResponse.json()) as WalletAuthChallengeResponse;

    const signature = await transport.signChallenge(challenge.message, scheme);
    if (!signature) {
      throw new Error('Wallet returned an invalid auth challenge signature.');
    }

    const verifyResponse = await fetch(`${authApiUrl}/auth/verify`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        challengeId: challenge.challengeId,
        message: challenge.message,
        address: citizenAddress,
        signature,
        scheme,
        publicKey: challengePublicKey,
      }),
    });
    if (!verifyResponse.ok) {
      const body = await verifyResponse.text();
      throw new Error(
        `Signature verification failed with status ${verifyResponse.status}: ${body}`,
      );
    }
    const verified = (await verifyResponse.json()) as WalletAuthVerifyResponse;
    const token = typeof verified.token === 'string' ? verified.token.trim() : '';
    if (!token) {
      throw new Error('Wallet auth backend did not return a session token.');
    }
    window.localStorage.setItem(AUTH_SESSION_KEY, token);
    await syncWalletHandshakeState();
    setStatus(
      `Wallet login successful via ${transport.label} (${useHybrid ? 'post-quantum' : `classical signature,${classicalReason}`}). `
      + `Signer ${DID_KEY_PREFIX}${signerPublicKey.slice(0, 12)}… (derived login id ${citizenAddress}).`,
    );
  }, [authApiUrl, deriveCitizenAddress, normalizeSignerPublicKey, syncWalletHandshakeState]);

  const loginWithExtension = useCallback(async () => {
    setChooserOpen(false);
    setBusy(true);
    setStatus('Connecting browser extension and requesting one-time login challenge...');
    try {
      const provider = detectProvider();
      if (!provider) {
        throw new Error('Citizen wallet extension was not detected in this browser.');
      }
      saveTransport({ kind: 'extension' });
      await runAuthFlow({
        label: 'browser extension',
        getSigner: async () => (await provider.request({ method: 'ctzn_getCitizenSigner' })) as CitizenSigner,
        signChallenge: async (message) => {
          const result = await provider.request({
            method: 'ctzn_signAuthChallenge',
            params: [message],
          }) as CitizenChallengeSignature;
          return typeof result?.signature === 'string' ? result.signature.trim() : '';
        },
      });
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Unknown wallet login error.';
      setStatus(`Wallet login failed: ${message}`);
    } finally {
      setBusy(false);
    }
  }, [runAuthFlow]);

  const loginWithMobile = useCallback(async () => {
    setChooserOpen(true);
    setBusy(true);
    setMobileStep('pairing');
    setMobileQr(null);
    setMobileUri(null);
    setMobileError(null);
    setStatus('Scan the QR code with the Citizen mobile wallet to pair.');

    let session: CitizenLinkSession | null = null;
    try {
      session = await createLinkSession();
      const qr = await QRCode.toDataURL(session.pairingUrl, { margin: 1, width: 260 });
      setMobileQr(qr);
      setMobileUri(session.pairingUrl);
      setMobileStep('approving');
      setStatus('Waiting for the mobile wallet to approve the pairing...');
      await waitForLinkSession(session, 180_000);
      setMobileStep('idle');
      setMobileQr(null);
      setMobileUri(null);
      setStatus('Mobile wallet paired. Requesting login signature...');

      const linkedSession = session;
      const account = await fetchLinkAccount(linkedSession);
      await runAuthFlow({
        label: 'mobile app',
        loginPublicKeyHex: account?.loginPublicKeyHex ?? null,
        loginPublicKeyUnavailable: account?.loginPublicKeyUnavailable ?? null,
        getSigner: async () => (await linkRequest(
          linkedSession,
          'ctzn_getCitizenSigner',
          [],
        )) as CitizenSigner,
        signChallenge: async (message, scheme) => {
          const result = await linkRequest(
            linkedSession,
            'ctzn_signAuthChallenge',
            scheme === 'citizen_hybrid_ed25519_mldsa65'
              ? [{ message, scheme }]
              : [message],
          ) as CitizenChallengeSignature;
          return typeof result?.signature === 'string' ? result.signature.trim() : '';
        },
      });
      saveTransport({
        kind: 'mobile-link',
        sessionId: linkedSession.sessionId,
        relayUrl: linkedSession.baseUrl,
        dappToken: linkedSession.dappToken,
        expiresAt: linkedSession.expiresAt ?? '',
      });
      setChooserOpen(false);
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Unknown mobile wallet login error.';
      setMobileError(message);
      setStatus(`Mobile wallet login failed: ${message}`);
      if (session) {
        await disconnectLinkSession(session);
      }
    } finally {
      setBusy(false);
      setMobileStep('idle');
    }
  }, [runAuthFlow]);

  const extensionAvailable = useMemo(
    () => typeof window !== 'undefined' && Boolean(detectProvider()),
    [],
  );

  const disconnectWallet = useCallback(async () => {
    const transport = loadTransport();
    if (transport?.kind === 'mobile-link') {
      await disconnectLinkSession({
        sessionId: transport.sessionId,
        pairingUrl: '',
        dappToken: transport.dappToken,
        baseUrl: transport.relayUrl,
      });
    }
    clearTransport();
    window.localStorage.removeItem(AUTH_SESSION_KEY);
    setWalletPublicKey(null);
    setStatus('Wallet disconnected. Connect a wallet to continue onboarding.');
  }, []);

  return (
    <div className="flex flex-col items-end gap-2">
      <button
        type="button"
        className="rounded-full border border-cyan-300/40 px-4 py-1.5 text-center text-xs font-semibold tracking-[0.08em] text-cyan-200 transition-colors hover:border-cyan-200 hover:text-cyan-100 disabled:cursor-not-allowed disabled:opacity-70"
        onClick={() => setChooserOpen(true)}
        disabled={busy}
        title={walletPublicKey ?? 'Connect Wallet'}
      >
        {busy ? 'Connecting…' : formatWalletButtonLabel(walletPublicKey)}
      </button>
      <p className="max-w-[20rem] text-right text-[0.65rem] leading-relaxed tracking-[0.04em] text-slate-300/80">{status}</p>
      {walletPublicKey ? (
        <button
          type="button"
          className="text-[0.6rem] font-semibold tracking-[0.08em] text-slate-400 underline decoration-dotted hover:text-slate-200"
          onClick={() => {
            void disconnectWallet();
          }}
        >
          Disconnect wallet
        </button>
      ) : null}

      {chooserOpen && typeof document !== 'undefined' ? createPortal(
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/80 p-4"
          role="dialog"
          aria-modal="true"
          onClick={() => {
            setChooserOpen(false);
            setMobileQr(null);
            setMobileUri(null);
            setMobileStep('idle');
            setMobileError(null);
          }}
        >
          <div
            className="w-full max-w-sm rounded-2xl border border-cyan-300/25 bg-slate-900 p-5 text-left shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="mb-3 flex items-center justify-between">
              <h2 className="text-sm font-semibold tracking-[0.08em] text-cyan-100">CONNECT WALLET</h2>
              <button
                type="button"
                className="text-slate-400 hover:text-slate-200"
                onClick={() => {
                  setChooserOpen(false);
                  setMobileQr(null);
                  setMobileUri(null);
                  setMobileStep('idle');
                  setMobileError(null);
                }}
                aria-label="Close wallet chooser"
              >
                ✕
              </button>
            </div>

            <button
              type="button"
              className="mb-2 w-full rounded-xl border border-cyan-300/30 bg-slate-950/70 px-4 py-3 text-left text-sm text-slate-100 transition-colors hover:border-cyan-200 disabled:opacity-50"
              onClick={() => {
                void loginWithExtension();
              }}
              disabled={busy || mobileStep !== 'idle'}
            >
              <span className="block font-semibold">Browser extension</span>
              <span className="block text-xs text-slate-400">
                {extensionAvailable ? 'Sign in with the Citizen browser wallet.' : 'Extension not detected in this browser.'}
              </span>
            </button>

            <button
              type="button"
              className="w-full rounded-xl border border-cyan-300/30 bg-slate-950/70 px-4 py-3 text-left text-sm text-slate-100 transition-colors hover:border-cyan-200 disabled:opacity-50"
              onClick={() => {
                void loginWithMobile();
              }}
              disabled={busy || mobileStep !== 'idle'}
            >
              <span className="block font-semibold">Mobile app</span>
              <span className="block text-xs text-slate-400">
                Pair the Citizen mobile wallet over Citizen Link (our own relay, no third party).
              </span>
            </button>

            {mobileQr ? (
              <div className="mt-4 flex flex-col items-center gap-2">
                {/* eslint-disable-next-line @next/next/no-img-element */}
                <img src={mobileQr} alt="WalletConnect pairing QR code" width={220} height={220} className="rounded-lg bg-white p-2" />
                {mobileUri ? (
                  <p className="w-full break-all rounded bg-slate-950/70 p-2 text-center text-[0.6rem] text-slate-400">
                    {mobileUri}
                  </p>
                ) : null}
                {mobileUri && /\/\/(127\.0\.0\.1|localhost)[:/]/.test(mobileUri) ? (
                  <p className="w-full rounded bg-amber-500/10 p-2 text-xs text-amber-200">
                    This pairing URL points at 127.0.0.1, which a phone cannot reach. Start the relay
                    with AUTH_PUBLIC_BASE_URL set to a host the phone can reach.
                  </p>
                ) : null}
                <p className="text-xs text-cyan-200">
                  {mobileStep === 'approving' ? 'Waiting for wallet approval…' : 'Preparing pairing…'}
                </p>
              </div>
            ) : null}

            {mobileError ? (
              <p className="mt-3 rounded bg-rose-500/10 p-2 text-xs text-rose-200">{mobileError}</p>
            ) : null}
          </div>
        </div>,
        document.body,
      ) : null}
    </div>
  );
}
