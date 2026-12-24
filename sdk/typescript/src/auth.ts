import { HYBRID_SIGNATURE_SCHEME_LABEL, verifyHybrid, type HybridPublicKeys } from "./pqsign.js";

export const AUTH_SIGNING_DOMAIN = "citizen.auth.login.v1";
export const AUTH_CHALLENGE_FORMAT = "citizen-auth-challenge/v1";
export const AUTH_RESPONSE_FORMAT = "citizen-auth-response/v1";
export const DID_PREFIX = `did:key:${HYBRID_SIGNATURE_SCHEME_LABEL}:`;
export const CHALLENGE_BYTES = 32;
export const DEFAULT_CHALLENGE_TTL_MS = 300_000;

const TEXT_ENCODER = new TextEncoder();

export interface AuthChallengeRequest {
  format: typeof AUTH_CHALLENGE_FORMAT;
  challenge: string;
  origin: string;
  rp_name?: string;
  issued_at_ms: number;
  expires_at_ms: number;
}

export interface AuthChallengeResponse {
  format: typeof AUTH_RESPONSE_FORMAT;
  wallet_did: string;
  challenge: string;
  origin: string;
  signature: string;
}

export interface VerifiedAuth {
  did: string;
  origin: string;
  challenge: string;
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function fromHex(hex: string): Uint8Array {
  if (hex.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(hex)) {
    throw new Error("invalid hex string");
  }
  const bytes = new Uint8Array(hex.length / 2);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = parseInt(hex.slice(index * 2, index * 2 + 2), 16);
  }
  return bytes;
}

/**
 * Canonical relying-party origin: lowercase scheme and host, default ports
 * dropped, no path, query or fragment. Two spellings of the same origin must
 * normalize to one string, because the origin is signed.
 */
export function normalizeOrigin(origin: string): string {
  const url = new URL(origin);
  if (!/^https?:$/.test(url.protocol)) {
    throw new Error(`origin must be http or https: ${origin}`);
  }
  if (url.username || url.password) {
    throw new Error("origin must not carry credentials");
  }
  if ((url.pathname && url.pathname !== "/") || url.search || url.hash) {
    throw new Error(`origin must be scheme and host only: ${origin}`);
  }
  const host = url.hostname.toLowerCase();
  const port = url.port;
  const defaultPort = url.protocol === "https:" ? "443" : "80";
  const netloc = port && port !== defaultPort ? `${host}:${port}` : host;
  return `${url.protocol}//${netloc}`;
}

function secureRandomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  globalThis.crypto.getRandomValues(bytes);
  return bytes;
}

/** Issues a single-use challenge bound to one origin. */
export function issueChallenge({
  origin,
  rpName,
  ttlMs = DEFAULT_CHALLENGE_TTL_MS,
  now = Date.now(),
  random = secureRandomBytes
}: {
  origin: string;
  rpName?: string;
  ttlMs?: number;
  now?: number;
  random?: (length: number) => Uint8Array;
}): AuthChallengeRequest {
  if (ttlMs <= 0 || ttlMs > 900_000) {
    throw new Error("challenge ttl must be between 1 and 900000 ms");
  }
  const request: AuthChallengeRequest = {
    format: AUTH_CHALLENGE_FORMAT,
    challenge: toHex(random(CHALLENGE_BYTES)),
    origin: normalizeOrigin(origin),
    issued_at_ms: now,
    expires_at_ms: now + ttlMs
  };
  if (rpName) request.rp_name = rpName;
  return request;
}

/**
 * The exact bytes a wallet signs: `origin || 0x00 || challenge`. Origin first
 * so a signature made for one relying party can never verify for another.
 */
export function authMessage(origin: string, challenge: string): Uint8Array {
  const originBytes = TEXT_ENCODER.encode(normalizeOrigin(origin));
  const challengeBytes = TEXT_ENCODER.encode(challenge);
  const message = new Uint8Array(originBytes.length + 1 + challengeBytes.length);
  message.set(originBytes, 0);
  message[originBytes.length] = 0;
  message.set(challengeBytes, originBytes.length + 1);
  return message;
}

/** Splits a did:key hybrid DID into the two public keys verifyHybrid needs. */
export function publicKeysFromDid(did: string): HybridPublicKeys {
  if (!did.startsWith(DID_PREFIX)) {
    throw new Error("not a hybrid did:key");
  }
  const keyHex = did.slice(DID_PREFIX.length);
  if (keyHex.length !== 3968) {
    throw new Error("hybrid DID must embed 3968 hex characters of key material");
  }
  return {
    ed25519PublicKeyHex: keyHex.slice(0, 64),
    mldsaPublicKeyHex: keyHex.slice(64),
    publicKeyHex: keyHex,
    did
  };
}

/**
 * Verifies a response against the challenge this relying party issued. Every
 * failure is reported with the same message; details belong in server logs.
 */
export function verifyAuthResponse({
  request,
  response,
  now = Date.now()
}: {
  request: AuthChallengeRequest;
  response: AuthChallengeResponse;
  now?: number;
}): VerifiedAuth {
  const invalid = () => new Error("invalid sign-in");
  try {
    if (response.format !== AUTH_RESPONSE_FORMAT) throw invalid();
    if (request.format !== AUTH_CHALLENGE_FORMAT) throw invalid();
    if (now > request.expires_at_ms) throw invalid();
    if (normalizeOrigin(response.origin) !== normalizeOrigin(request.origin)) throw invalid();
    if (response.challenge !== request.challenge) throw invalid();
    const publicKeys = publicKeysFromDid(response.wallet_did);
    verifyHybrid({
      publicKeys,
      domain: AUTH_SIGNING_DOMAIN,
      message: authMessage(request.origin, request.challenge),
      signature: response.signature
    });
    return { did: response.wallet_did, origin: normalizeOrigin(request.origin), challenge: request.challenge };
  } catch {
    throw invalid();
  }
}

export interface ChallengeStore {
  put(request: AuthChallengeRequest): void;
  /** Removes and returns the challenge; a second call returns null. */
  consume(origin: string, challenge: string, now?: number): AuthChallengeRequest | null;
}

/**
 * In-memory single-use store. The entry is removed before the caller verifies,
 * so a replayed response cannot race the check. Durable stores must keep the
 * same rule: burn first, verify second.
 */
export class MemoryChallengeStore implements ChallengeStore {
  private readonly entries = new Map<string, AuthChallengeRequest>();

  private static key(origin: string, challenge: string): string {
    return `${normalizeOrigin(origin)}\u0000${challenge}`;
  }

  put(request: AuthChallengeRequest): void {
    this.entries.set(MemoryChallengeStore.key(request.origin, request.challenge), request);
  }

  consume(origin: string, challenge: string, now = Date.now()): AuthChallengeRequest | null {
    const key = MemoryChallengeStore.key(origin, challenge);
    const request = this.entries.get(key);
    if (!request) return null;
    this.entries.delete(key);
    if (now > request.expires_at_ms) return null;
    return request;
  }

  size(): number {
    return this.entries.size;
  }
}

/**
 * Minimal session token: `base64url(json) "." base64url(hmac)`. The signed
 * challenge authenticates once; this token is what the app carries afterwards.
 */
export interface SessionClaims {
  did: string;
  origin: string;
  iat: number;
  exp: number;
}

function base64UrlEncode(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function base64UrlDecode(text: string): Uint8Array {
  const padded = text.replace(/-/g, "+").replace(/_/g, "/");
  const binary = atob(padded + "=".repeat((4 - (padded.length % 4)) % 4));
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

async function hmacKey(secret: Uint8Array): Promise<CryptoKey> {
  // Copy into a plain ArrayBuffer-backed view: WebCrypto rejects views over
  // SharedArrayBuffer.
  const keyBytes = new Uint8Array(secret.length);
  keyBytes.set(secret);
  return globalThis.crypto.subtle.importKey(
    "raw",
    keyBytes,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign", "verify"]
  );
}

export async function mintSessionToken({
  secret,
  did,
  origin,
  ttlMs = 12 * 60 * 60 * 1000,
  now = Date.now()
}: {
  secret: Uint8Array;
  did: string;
  origin: string;
  ttlMs?: number;
  now?: number;
}): Promise<string> {
  const claims: SessionClaims = { did, origin: normalizeOrigin(origin), iat: now, exp: now + ttlMs };
  const payload = base64UrlEncode(TEXT_ENCODER.encode(JSON.stringify(claims)));
  const key = await hmacKey(secret);
  const signature = await globalThis.crypto.subtle.sign("HMAC", key, TEXT_ENCODER.encode(payload));
  return `${payload}.${base64UrlEncode(new Uint8Array(signature))}`;
}

export async function verifySessionToken({
  secret,
  token,
  now = Date.now()
}: {
  secret: Uint8Array;
  token: string;
  now?: number;
}): Promise<SessionClaims> {
  const invalid = () => new Error("invalid session");
  const [payload, signature] = token.split(".");
  if (!payload || !signature) throw invalid();
  const key = await hmacKey(secret);
  const signatureBytes = new Uint8Array(base64UrlDecode(signature));
  const valid = await globalThis.crypto.subtle.verify(
    "HMAC",
    key,
    signatureBytes,
    TEXT_ENCODER.encode(payload)
  );
  if (!valid) throw invalid();
  const claims = JSON.parse(new TextDecoder().decode(base64UrlDecode(payload))) as SessionClaims;
  if (now > claims.exp) throw invalid();
  return claims;
}
