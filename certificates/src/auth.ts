/**
 * Wallet-based access control for the certificate app.
 *
 * Login is an Ed25519 challenge-response against the Citizen browser wallet
 * (`ctzn_signAuthChallenge`): the server issues a nonce, the wallet signs
 * it with the wallet's protocol signer key, the server verifies against the
 * claimed `did:key:ed25519:<hex>` and mint an HMAC session cookie.
 *
 * Sessions carry: signer did, wallet reader did (`did:key:x25519:<hex>`,
 * `null` when the wallet did not share one), and the admin flag (set when
 * the signer did equals the configured admin signer did).
 */

import { createHmac, randomBytes, timingSafeEqual } from "node:crypto";
import { verifyMessage } from "./envelope.ts";

export interface SessionPayload {
  did: string;
  reader_did: string | null;
  reader_public_key_hex: string | null;
  admin: boolean;
  issued_at: number;
  expires_at: number;
}

const CHALLENGE_TTL_MS = 5 * 60 * 1000;
const X25519_DID_PREFIX = "did:key:x25519:";

function normalizeSignerDid(did: string): { did: string; publicKeyHex: string } | null {
  const prefix = "did:key:ed25519:";
  const trimmed = did.trim().toLowerCase();
  if (!trimmed.startsWith(prefix)) return null;
  const publicKeyHex = trimmed.slice(prefix.length);
  return /^[a-f0-9]{64}$/.test(publicKeyHex) ? { did: trimmed, publicKeyHex } : null;
}

function base64UrlToBuffer(value: string): Buffer | null {
  if (!/^[A-Za-z0-9_-]+$/.test(value)) return null;
  const padded = value + "=".repeat((4 - (value.length % 4)) % 4);
  const buffer = Buffer.from(padded, "base64");
  return buffer.length === 64 ? buffer : null;
}

export class AuthService {
  private readonly adminSignerDid: string;
  private readonly secret: Buffer;
  private readonly sessionTtlSecs: number;
  private readonly challenges = new Map<string, { did: string; expiresAt: number }>();

  constructor(params: { adminSignerDid: string; sessionSecretHex: string; sessionTtlSecs: number }) {
    this.adminSignerDid = params.adminSignerDid.toLowerCase();
    this.secret = Buffer.from(params.sessionSecretHex, "hex");
    this.sessionTtlSecs = params.sessionTtlSecs;
  }

  issueChallenge(did: string): { challenge: string; issued_at: string; expires_at: string } {
    const normalized = normalizeSignerDid(did);
    if (!normalized) {
      throw new Error("did must be did:key:ed25519:<64-hex>");
    }
    const nonce = randomBytes(24).toString("hex");
    const issuedAt = Date.now();
    const expiresAt = issuedAt + CHALLENGE_TTL_MS;
    const message = `citizen-certificates-login:${normalized.did}:${nonce}:${issuedAt}`;
    this.challenges.set(message, { did: normalized.did, expiresAt });
    if (this.challenges.size > 1000) this.pruneChallenges(Date.now());
    return {
      challenge: message,
      issued_at: new Date(issuedAt).toISOString(),
      expires_at: new Date(expiresAt).toISOString(),
    };
  }

  verify(params: {
    did: string;
    signature: string;
    challenge: string;
    readerDid?: string;
  }): SessionPayload {
    const normalized = normalizeSignerDid(params.did);
    if (!normalized) throw new Error("did must be did:key:ed25519:<64-hex>");
    const message = params.challenge.trim();
    const pending = this.challenges.get(message);
    if (!pending) {
      throw new Error("unknown or already-used challenge");
    }
    this.challenges.delete(message);
    if (Date.now() > pending.expiresAt + 60_000) {
      throw new Error("challenge expired");
    }
    if (pending.did !== normalized.did || !message.includes(normalized.did)) {
      throw new Error("challenge was issued for a different did");
    }
    const signatureBuffer = base64UrlToBuffer(params.signature.trim());
    if (!signatureBuffer) {
      throw new Error("signature must be base64url-encoded ed25519 (64 bytes)");
    }
    if (!verifyMessage(message, signatureBuffer.toString("hex"), normalized.publicKeyHex)) {
      throw new Error("signature verification failed");
    }

    let readerDid: string | null = null;
    let readerPublicKeyHex: string | null = null;
    const candidateReader = params.readerDid?.trim().toLowerCase() ?? "";
    if (candidateReader.startsWith(X25519_DID_PREFIX)) {
      const hex = candidateReader.slice(X25519_DID_PREFIX.length);
      if (/^[a-f0-9]{64}$/.test(hex)) {
        readerDid = candidateReader;
        readerPublicKeyHex = hex;
      }
    }

    const now = Math.floor(Date.now() / 1000);
    return {
      did: normalized.did,
      reader_did: readerDid,
      reader_public_key_hex: readerPublicKeyHex,
      admin: normalized.did === this.adminSignerDid,
      issued_at: now,
      expires_at: now + this.sessionTtlSecs,
    };
  }

  mintToken(session: SessionPayload): string {
    const body = Buffer.from(JSON.stringify(session), "utf8").toString("base64url");
    const mac = createHmac("sha256", this.secret).update(body).digest("base64url");
    return `${body}.${mac}`;
  }

  verifyToken(token: string | undefined): SessionPayload | null {
    if (!token) return null;
    const [body, mac] = token.split(".");
    if (!body || !mac) return null;
    const expected = createHmac("sha256", this.secret).update(body).digest();
    let observed: Buffer;
    try {
      observed = Buffer.from(mac.replace(/-/g, "+").replace(/_/g, "/"), "base64");
    } catch {
      return null;
    }
    if (observed.length !== expected.length || !timingSafeEqual(observed, expected)) return null;
    try {
      const session = JSON.parse(Buffer.from(body, "base64url").toString("utf8")) as SessionPayload;
      if (session.expires_at <= Math.floor(Date.now() / 1000)) return null;
      return session;
    } catch {
      return null;
    }
  }

  private pruneChallenges(now: number): void {
    for (const [nonce, entry] of this.challenges) {
      if (entry.expiresAt < now) this.challenges.delete(nonce);
    }
  }
}

export function sessionFromCookie(cookieHeader: string | undefined, auth: AuthService): SessionPayload | null {
  if (!cookieHeader) return null;
  for (const part of cookieHeader.split(";")) {
    const [name, ...rest] = part.trim().split("=");
    if (name === "cert_session") {
      return auth.verifyToken(decodeURIComponent(rest.join("=")));
    }
  }
  return null;
}

export function sessionCookie(token: string, maxAgeSecs: number): string {
  return `cert_session=${encodeURIComponent(token)}; Path=/; HttpOnly; SameSite=Lax; Max-Age=${maxAgeSecs}`;
}

export function clearSessionCookie(): string {
  return "cert_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0";
}
