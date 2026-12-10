import type { LoginScheme } from './walletLogin';

/**
 * Signing domain for admin contract actions. The wallet must use it so an admin
 * message signature cannot be replayed as a login or a ledger entry, and it
 * matches `citizen.contract.v1` on the contract host side.
 */
export const ADMIN_SIGNING_DOMAIN = 'citizen.contract.v1';

export const HYBRID_LOGIN_SCHEME: LoginScheme = 'citizen_hybrid_ed25519_mldsa65';
export const CLASSICAL_LOGIN_SCHEME: LoginScheme = 'citizen_ed25519';

/** Signer for `ctzn_signAuthChallenge`, provided by the active transport. */
export type ChallengeSigner = (
  message: string,
  scheme: LoginScheme,
  domain: string,
) => Promise<string>;

/**
 * Normalises what a wallet returns into the form the admin contract expects.
 * Hybrid signatures are already the labelled `hybrid-ed25519-mldsa65:...`
 * string, while classical ones may arrive as base64url or plain hex.
 */
export function normalizeAdminSignature(signature: string, hybrid: boolean): string {
  const trimmed = signature.trim();
  if (!trimmed) {
    throw new Error('Wallet did not return a signature');
  }
  if (hybrid) {
    if (!trimmed.startsWith('hybrid-ed25519-mldsa65:')) {
      throw new Error('Wallet returned a non-hybrid signature for a hybrid admin action');
    }
    return trimmed;
  }
  if (/^[0-9a-fA-F]{128}$/.test(trimmed)) {
    return trimmed.toLowerCase();
  }
  const base64 = trimmed.replace(/-/g, '+').replace(/_/g, '/');
  const padded = base64.padEnd(base64.length + ((4 - (base64.length % 4)) % 4), '=');
  const bytes = Uint8Array.from(atob(padded), (character) => character.charCodeAt(0));
  if (bytes.length !== 64) {
    throw new Error(`Wallet returned a ${bytes.length}-byte signature, expected 64`);
  }
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

/**
 * Signs an admin message through whichever wallet transport the console is
 * connected with: the injected extension provider or a paired mobile wallet.
 */
export async function signAdminMessage({
  message,
  hybrid,
  signChallenge,
}: {
  message: string;
  hybrid: boolean;
  signChallenge: ChallengeSigner;
}): Promise<string> {
  const scheme = hybrid ? HYBRID_LOGIN_SCHEME : CLASSICAL_LOGIN_SCHEME;
  const signature = await signChallenge(message, scheme, ADMIN_SIGNING_DOMAIN);
  return normalizeAdminSignature(signature, hybrid);
}
