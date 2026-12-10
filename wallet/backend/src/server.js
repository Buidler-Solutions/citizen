import { createHash, createHmac, createPublicKey, randomBytes, randomUUID, timingSafeEqual, verify as verifySignature } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { URL } from "node:url";
import { verifyMessage, verifyTypedData } from "ethers";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";

const PORT = Number(process.env.PORT ?? 4499);
const CHALLENGE_TTL_MS = Number(process.env.AUTH_CHALLENGE_TTL_MS ?? 5 * 60 * 1000);
const SESSION_TTL_MS = Number(process.env.AUTH_SESSION_TTL_MS ?? 30 * 60 * 1000);
const MAX_VERIFY_ATTEMPTS = Number(process.env.AUTH_MAX_VERIFY_ATTEMPTS ?? 5);
const RATE_LIMIT_WINDOW_MS = Number(process.env.AUTH_RATE_LIMIT_WINDOW_MS ?? 60 * 1000);
const RATE_LIMIT_MAX = Number(process.env.AUTH_RATE_LIMIT_MAX ?? 30);
const SESSION_SIGNING_SECRET = process.env.AUTH_SESSION_SECRET ?? "dev-insecure-secret-change-me";
const SESSION_SIGNING_SECRETS = process.env.AUTH_SESSION_SECRETS ?? "";
const TOKEN_ISSUER = process.env.AUTH_TOKEN_ISSUER ?? "citizen-wallet-auth-backend";
const TOKEN_AUDIENCE = process.env.AUTH_TOKEN_AUDIENCE ?? "citizen-dapps";

// Post-quantum login policy for classical challenge schemes:
//   off      classical wallets keep working even after they enroll a hybrid key
//   enrolled classical schemes are refused once that wallet has a hybrid key
//   always   classical schemes are refused for every wallet (cutover)
const REQUIRE_HYBRID = ["off", "enrolled", "always"].includes(
  (process.env.AUTH_REQUIRE_HYBRID ?? "enrolled").trim().toLowerCase(),
)
  ? (process.env.AUTH_REQUIRE_HYBRID ?? "enrolled").trim().toLowerCase()
  : "enrolled";

const ALLOWED_NETWORKS = new Set(["mainnet", "futurenet", "testnet", "localnode"]);
const ALLOWED_ORIGINS = new Set(
  (process.env.AUTH_ALLOWED_ORIGINS
    ?? "http://localhost:3000,http://127.0.0.1:3000,http://localhost:3001,http://127.0.0.1:3001,http://localhost:5177,http://127.0.0.1:5177")
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean)
);

// A locally run dev surface (onboarding, election console) may be opened from a
// phone over the LAN, where the origin is a private address rather than
// localhost. Those origins are allowed so the phone can reach the wallet auth
// backend, while anything public still has to be listed explicitly.
function isPrivateNetworkHost(hostname) {
  if (!hostname) return false;
  const host = hostname.replace(/^\[|\]$/g, "");
  if (host === "localhost" || host === "127.0.0.1" || host === "::1") return true;
  const parts = host.split(".").map(Number);
  if (parts.length !== 4 || parts.some((value) => !Number.isInteger(value))) return false;
  const [a, b] = parts;
  return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31);
}

function isOriginAllowed(origin) {
  if (!origin) return true;
  if (ALLOWED_ORIGINS.has(origin)) return true;
  try {
    const url = new URL(origin);
    if (url.protocol !== "http:" && url.protocol !== "https:") return false;
    return isPrivateNetworkHost(url.hostname);
  } catch {
    return false;
  }
}

const LINK_TTL_MS = Number(process.env.AUTH_LINK_TTL_MS ?? 30 * 60 * 1000);
const LINK_REQUEST_TTL_MS = Number(process.env.AUTH_LINK_REQUEST_TTL_MS ?? 2 * 60 * 1000);
const LINK_ALLOWED_METHODS = new Set([
  "ctzn_getCitizenSigner",
  "ctzn_signAuthChallenge",
  "ctzn_signCitizenTx",
  "ctzn_getEncryptionPublicKey",
  "ctzn_getKeyMaterial",
  "ctzn_decryptTransaction",
  "ctzn_confirmCitizenTxSubmission",
]);

const dataDir = path.resolve(process.cwd(), "data");
const statePath = path.join(dataDir, "wallet-auth-state.json");
const auditPath = path.join(dataDir, "wallet-auth-audit.log");

function parseSigningKeys() {
  const configured = SESSION_SIGNING_SECRETS
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean)
    .map((entry) => {
      const [kid, secret] = entry.split(":", 2).map((value) => value?.trim());
      return kid && secret ? { kid, secret } : null;
    })
    .filter(Boolean);

  if (configured.length > 0) {
    return configured;
  }

  return [{ kid: "v1", secret: SESSION_SIGNING_SECRET }];
}

const signingKeys = parseSigningKeys();
const activeSigningKey = signingKeys[0];

function enforceSecretPolicy() {
  const minLength = 32;
  if (process.env.NODE_ENV === "production") {
    if (!activeSigningKey?.secret || activeSigningKey.secret.length < minLength) {
      throw new Error(`AUTH_SESSION_SECRET/AUTH_SESSION_SECRETS must be at least ${minLength} chars in production`);
    }
    if (activeSigningKey.secret === "dev-insecure-secret-change-me") {
      throw new Error("Default dev auth secret is forbidden in production");
    }
  }
}

/**
 * @typedef {{
 *   id: string;
 *   wallet: string;
 *   domain: string;
 *   uri: string;
 *   network: string;
 *   nonce: string;
 *   message: string;
 *   createdAt: number;
 *   expiresAt: number;
 *   consumed: boolean;
 *   consumedAt?: number;
 *   verifyAttempts: number;
 *   ipAddress: string;
 * }} AuthChallenge
 */

/**
 * @typedef {{
 *   sessionId: string;
 *   wallet: string;
 *   network: string;
 *   issuedAt: number;
 *   expiresAt: number;
 *   revoked: boolean;
 *   revokedAt?: number;
 * }} WalletSession
 */

/** @type {Map<string, AuthChallenge>} */
const challenges = new Map();
const linkSessions = new Map();
/** @type {Map<string, WalletSession>} */
const sessions = new Map();
/** @type {Map<string, { count: number; resetsAt: number }>} */
const rateLimitBuckets = new Map();

function ensureDataDir() {
  fs.mkdirSync(dataDir, { recursive: true });
}

function appendAudit(event, payload = {}) {
  ensureDataDir();
  const line = JSON.stringify({
    event,
    at: new Date().toISOString(),
    ...payload
  });
  fs.appendFileSync(auditPath, `${line}\n`);
}

function persistState() {
  ensureDataDir();
  const payload = {
    challenges: Array.from(challenges.values()),
    sessions: Array.from(sessions.values()),
    hybridEnrollments: Array.from(hybridEnrollments.entries()).map(([address, keys]) => ({
      address,
      ...keys,
    }))
  };
  fs.writeFileSync(statePath, JSON.stringify(payload, null, 2));
}

function loadState() {
  if (!fs.existsSync(statePath)) {
    return;
  }
  try {
    const raw = JSON.parse(fs.readFileSync(statePath, "utf8"));
    const now = Date.now();
    for (const challenge of Array.isArray(raw.challenges) ? raw.challenges : []) {
      if (typeof challenge?.id !== "string" || challenge.expiresAt <= now) {
        continue;
      }
      challenges.set(challenge.id, challenge);
    }
    for (const session of Array.isArray(raw.sessions) ? raw.sessions : []) {
      if (typeof session?.sessionId !== "string" || session.expiresAt <= now || session.revoked) {
        continue;
      }
      sessions.set(session.sessionId, session);
    }
    for (const enrollment of Array.isArray(raw.hybridEnrollments) ? raw.hybridEnrollments : []) {
      if (
        typeof enrollment?.address !== "string" ||
        typeof enrollment?.ed25519PublicKey !== "string" ||
        typeof enrollment?.mldsaPublicKey !== "string"
      ) {
        continue;
      }
      hybridEnrollments.set(enrollment.address, {
        publicKeyHex: `${enrollment.ed25519PublicKey}${enrollment.mldsaPublicKey}`,
        ed25519PublicKey: enrollment.ed25519PublicKey,
        mldsaPublicKey: enrollment.mldsaPublicKey,
        enrolledAt: Number(enrollment.enrolledAt ?? now),
      });
    }
  } catch {
    appendAudit("state_load_error");
  }
}

function clearExpired() {
  const now = Date.now();
  for (const [id, challenge] of challenges.entries()) {
    if (challenge.expiresAt <= now || challenge.consumed) {
      challenges.delete(id);
    }
  }
  for (const [id, session] of sessions.entries()) {
    if (session.expiresAt <= now || session.revoked) {
      sessions.delete(id);
    }
  }
  for (const [id, linkSession] of linkSessions.entries()) {
    if (linkSession.expiresAt <= now) {
      linkSessions.delete(id);
    }
  }
  persistState();
}

function writeJson(res, status, payload, origin = "") {
  const safeOrigin = isOriginAllowed(origin) && origin ? origin : "";
  res.writeHead(status, {
    "content-type": "application/json",
    "access-control-allow-origin": safeOrigin || Array.from(ALLOWED_ORIGINS)[0] || "*",
    "access-control-allow-headers": "content-type,authorization",
    "access-control-allow-methods": "GET,POST,OPTIONS"
  });
  res.end(JSON.stringify(payload));
}

function normalizeWallet(wallet) {
  if (typeof wallet !== "string") {
    return null;
  }
  const value = wallet.trim().toLowerCase();
  return /^0x[a-f0-9]{40}$/.test(value) ? value : null;
}

function normalizeCitizenAddress(address) {
  if (typeof address !== "string") {
    return null;
  }
  const value = address.trim().toLowerCase();
  return /^ctzn:[0-9a-f]{40}$/.test(value) ? value : null;
}

function normalizeEd25519PublicKey(publicKey) {
  if (typeof publicKey !== "string") {
    return null;
  }
  const value = publicKey.trim().toLowerCase().replace(/^did:key:ed25519:/, "");
  return /^[0-9a-f]{64}$/.test(value) ? value : null;
}

function decodeEd25519Signature(signature) {
  const trimmed = signature.trim();
  if (/^[0-9a-fA-F]{128}$/.test(trimmed)) {
    return Buffer.from(trimmed, "hex");
  }
  const normalized = trimmed.replace(/-/g, "+").replace(/_/g, "/");
  const padded = normalized.padEnd(normalized.length + ((4 - (normalized.length % 4)) % 4), "=");
  return Buffer.from(padded, "base64");
}

function verifyEd25519ChallengeSignature(publicKeyHex, message, signature) {
  try {
    const raw = Buffer.from(publicKeyHex, "hex");
    const spkiPrefix = Buffer.from("302a300506032b6570032100", "hex");
    const key = createPublicKey({
      key: Buffer.concat([spkiPrefix, raw]),
      format: "der",
      type: "spki",
    });
    return verifySignature(null, Buffer.from(message, "utf8"), key, decodeEd25519Signature(signature));
  } catch {
    return false;
  }
}

// Hybrid (post-quantum) login. The wire format matches wallet/browser/src/pqsign.ts:
// public key   = ed25519 (32 bytes) || ML-DSA-65 (1952 bytes)
// signature    = "hybrid-ed25519-mldsa65:" || ed25519 sig (64) || ML-DSA-65 sig (3309)
// signing input = domain || 0x00 || scheme label || 0x00 || challenge message
const HYBRID_SIGNATURE_LABEL = "hybrid-ed25519-mldsa65";
const HYBRID_CHALLENGE_SCHEME = "citizen_hybrid_ed25519_mldsa65";
const HYBRID_LOGIN_DOMAIN = "citizen.login.v1";
const ED25519_PUBLIC_KEY_BYTES = 32;
const MLDSA65_PUBLIC_KEY_BYTES = 1952;
const HYBRID_PUBLIC_KEY_BYTES = ED25519_PUBLIC_KEY_BYTES + MLDSA65_PUBLIC_KEY_BYTES;
const ED25519_SIGNATURE_BYTES = 64;
const MLDSA65_SIGNATURE_BYTES = 3309;
const HYBRID_SIGNATURE_BYTES = ED25519_SIGNATURE_BYTES + MLDSA65_SIGNATURE_BYTES;

// address -> { ed25519PublicKey, mldsaPublicKey, enrolledAt }. Persisted so the
// "classical logins are refused once a hybrid key exists" policy survives a
// restart, unlike challenges and sessions which expire.
const hybridEnrollments = new Map();

function strictHexBytes(value) {
  if (typeof value !== "string") return null;
  const trimmed = value.trim().toLowerCase();
  if (!/^[0-9a-f]*$/.test(trimmed) || trimmed.length % 2 !== 0) return null;
  return Buffer.from(trimmed, "hex");
}

function normalizeHybridPublicKey(value) {
  const bytes = strictHexBytes(value);
  if (!bytes || bytes.length !== HYBRID_PUBLIC_KEY_BYTES) return null;
  return {
    publicKeyHex: bytes.toString("hex"),
    ed25519PublicKey: bytes.subarray(0, ED25519_PUBLIC_KEY_BYTES).toString("hex"),
    mldsaPublicKey: bytes
      .subarray(ED25519_PUBLIC_KEY_BYTES, HYBRID_PUBLIC_KEY_BYTES)
      .toString("hex"),
  };
}

// The account address stays derived from the classical key so existing wallets
// keep their identity. Quantum resistance comes from the policy requiring the
// ML-DSA half, not from the address.
function citizenAddressFromEd25519PublicKey(ed25519PublicKeyHex) {
  const bytes = strictHexBytes(ed25519PublicKeyHex);
  if (!bytes || bytes.length !== ED25519_PUBLIC_KEY_BYTES) return null;
  const digest = createHash("sha256").update(bytes).digest("hex");
  return `ctzn:${digest.slice(0, 40)}`;
}

function hybridSigningPreimage(message) {
  const domainBytes = Buffer.from(HYBRID_LOGIN_DOMAIN, "utf8");
  const labelBytes = Buffer.from(HYBRID_SIGNATURE_LABEL, "utf8");
  const messageBytes = Buffer.from(message, "utf8");
  return Buffer.concat([
    domainBytes,
    Buffer.from([0]),
    labelBytes,
    Buffer.from([0]),
    messageBytes,
  ]);
}

function parseHybridSignature(signature) {
  if (typeof signature !== "string") return null;
  const prefix = `${HYBRID_SIGNATURE_LABEL}:`;
  if (!signature.startsWith(prefix)) return null;
  const bytes = strictHexBytes(signature.slice(prefix.length));
  if (!bytes || bytes.length !== HYBRID_SIGNATURE_BYTES) return null;
  return bytes;
}

function verifyHybridChallengeSignature(publicKeys, message, signature) {
  const signatureBytes = parseHybridSignature(signature);
  if (!signatureBytes) return false;
  const preimage = hybridSigningPreimage(message);
  const ed25519Signature = signatureBytes.subarray(0, ED25519_SIGNATURE_BYTES);
  const mldsaSignature = signatureBytes.subarray(ED25519_SIGNATURE_BYTES);

  try {
    const spkiPrefix = Buffer.from("302a300506032b6570032100", "hex");
    const ed25519Key = createPublicKey({
      key: Buffer.concat([
        spkiPrefix,
        Buffer.from(publicKeys.ed25519PublicKey, "hex"),
      ]),
      format: "der",
      type: "spki",
    });
    if (!verifySignature(null, preimage, ed25519Key, ed25519Signature)) {
      return false;
    }
  } catch {
    return false;
  }

  try {
    return ml_dsa65.verify(
      mldsaSignature,
      preimage,
      Buffer.from(publicKeys.mldsaPublicKey, "hex"),
    );
  } catch {
    return false;
  }
}

function classicalLoginRefused(address) {
  if (REQUIRE_HYBRID === "always") return true;
  if (REQUIRE_HYBRID !== "enrolled") return false;
  return hybridEnrollments.has(address);
}

function linkAuthorized(req, session, tokenField) {
  const header = typeof req.headers.authorization === "string" ? req.headers.authorization : "";
  const match = header.match(/^Bearer\s+(.+)$/i);
  const presented = match ? match[1].trim() : "";
  const expected = session[tokenField];
  if (!presented || !expected) {
    return false;
  }
  const presentedBuf = Buffer.from(presented, "utf8");
  const expectedBuf = Buffer.from(expected, "utf8");
  return presentedBuf.length === expectedBuf.length && timingSafeEqual(presentedBuf, expectedBuf);
}

function pairingBaseUrl(req) {
  const configured = process.env.AUTH_PUBLIC_BASE_URL?.trim();
  if (configured) {
    return configured.replace(/\/$/, "");
  }
  const host = typeof req.headers.host === "string" && req.headers.host ? req.headers.host : `127.0.0.1:${PORT}`;
  return `http://${host}`;
}

function normalizeNetwork(network) {
  if (typeof network !== "string") {
    return "futurenet";
  }
  const value = network.trim().toLowerCase();
  return ALLOWED_NETWORKS.has(value) ? value : "futurenet";
}

function createAuthMessage(challenge) {
  return [
    "Citizen Wallet Login",
    `Challenge: ${challenge.id}`,
    `Wallet: ${challenge.wallet}`,
    `Network: ${challenge.network}`,
    `Domain: ${challenge.domain}`,
    `URI: ${challenge.uri}`,
    `Nonce: ${challenge.nonce}`,
    `Issued At: ${new Date(challenge.createdAt).toISOString()}`,
    `Expires At: ${new Date(challenge.expiresAt).toISOString()}`
  ].join("\n");
}

function createAuthTypedData(challenge) {
  return {
    domain: {
      name: "Citizen Wallet Login",
      version: "1",
      chainId: 1
    },
    types: {
      CitizenLogin: [
        { name: "challengeId", type: "string" },
        { name: "wallet", type: "address" },
        { name: "network", type: "string" },
        { name: "domain", type: "string" },
        { name: "uri", type: "string" },
        { name: "nonce", type: "string" },
        { name: "issuedAt", type: "string" },
        { name: "expiresAt", type: "string" }
      ]
    },
    primaryType: "CitizenLogin",
    message: {
      challengeId: challenge.id,
      wallet: challenge.wallet,
      network: challenge.network,
      domain: challenge.domain,
      uri: challenge.uri,
      nonce: challenge.nonce,
      issuedAt: new Date(challenge.createdAt).toISOString(),
      expiresAt: new Date(challenge.expiresAt).toISOString()
    }
  };
}

function createSessionToken(session) {
  const header = Buffer.from(
    JSON.stringify({
      alg: "HS256",
      typ: "JWT",
      kid: activeSigningKey.kid
    }),
    "utf8"
  ).toString("base64url");
  const payload = Buffer.from(
    JSON.stringify({
      iss: TOKEN_ISSUER,
      aud: TOKEN_AUDIENCE,
      sub: session.wallet,
      sid: session.sessionId,
      wallet: session.wallet,
      network: session.network,
      iat: Math.floor(session.issuedAt / 1000),
      exp: Math.floor(session.expiresAt / 1000)
    }),
    "utf8"
  ).toString("base64url");
  const signingInput = `${header}.${payload}`;
  const signature = createHmac("sha256", activeSigningKey.secret).update(signingInput).digest("base64url");
  return `${header}.${payload}.${signature}`;
}

function parseSessionToken(token) {
  if (typeof token !== "string") {
    return null;
  }
  const parts = token.split(".");
  if (parts.length === 2) {
    // legacy support: payload.signature (pre-JWT format)
    const [payload, signature] = parts;
    const legacyExpected = createHmac("sha256", activeSigningKey.secret).update(payload).digest("base64url");
    const signatureBuf = Buffer.from(signature);
    const expectedBuf = Buffer.from(legacyExpected);
    if (signatureBuf.length !== expectedBuf.length || !timingSafeEqual(signatureBuf, expectedBuf)) {
      return null;
    }
    try {
      const decoded = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
      return decoded && typeof decoded.sid === "string" ? decoded : null;
    } catch {
      return null;
    }
  }
  if (parts.length !== 3) {
    return null;
  }
  const [header, payload, signature] = parts;
  let parsedHeader;
  try {
    parsedHeader = JSON.parse(Buffer.from(header, "base64url").toString("utf8"));
  } catch {
    return null;
  }
  if (!parsedHeader || parsedHeader.alg !== "HS256" || typeof parsedHeader.kid !== "string") {
    return null;
  }
  const signingKey = signingKeys.find((item) => item.kid === parsedHeader.kid);
  if (!signingKey) {
    return null;
  }
  const expected = createHmac("sha256", signingKey.secret)
    .update(`${header}.${payload}`)
    .digest("base64url");
  const signatureBuf = Buffer.from(signature, "utf8");
  const expectedBuf = Buffer.from(expected, "utf8");
  if (signatureBuf.length !== expectedBuf.length || !timingSafeEqual(signatureBuf, expectedBuf)) {
    return null;
  }
  try {
    const decoded = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
    if (!decoded || typeof decoded.sid !== "string" || decoded.iss !== TOKEN_ISSUER) {
      return null;
    }
    return decoded;
  } catch {
    return null;
  }
}

function getRateLimitBucket(key) {
  const now = Date.now();
  const existing = rateLimitBuckets.get(key);
  if (!existing || now >= existing.resetsAt) {
    const next = { count: 0, resetsAt: now + RATE_LIMIT_WINDOW_MS };
    rateLimitBuckets.set(key, next);
    return next;
  }
  return existing;
}

function isRateLimited(key) {
  const bucket = getRateLimitBucket(key);
  bucket.count += 1;
  return bucket.count > RATE_LIMIT_MAX;
}

async function parseBody(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(Buffer.from(chunk));
  }
  if (chunks.length === 0) {
    return {};
  }
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } catch {
    return null;
  }
}

loadState();
enforceSecretPolicy();
setInterval(clearExpired, 30_000).unref();

const server = http.createServer(async (req, res) => {
  const origin = typeof req.headers.origin === "string" ? req.headers.origin : "";
  const ipAddress = (req.headers["x-forwarded-for"] ?? req.socket.remoteAddress ?? "unknown").toString();

  if (!req.url) {
    writeJson(res, 400, { error: "missing request url" }, origin);
    return;
  }

  if (req.method === "OPTIONS") {
    writeJson(res, 204, {}, origin);
    return;
  }

  if (origin && !isOriginAllowed(origin)) {
    appendAudit("forbidden_origin", { origin, ipAddress });
    writeJson(res, 403, { error: "origin not allowed" }, origin);
    return;
  }

  if (isRateLimited(ipAddress)) {
    appendAudit("rate_limit_block", { ipAddress, origin });
    writeJson(res, 429, { error: "rate limit exceeded" }, origin);
    return;
  }

  const requestUrl = new URL(req.url, `http://127.0.0.1:${PORT}`);

  if (req.method === "GET" && requestUrl.pathname === "/health") {
    writeJson(
      res,
      200,
      {
        status: "ok",
        service: "citizen-wallet-auth-backend",
        challengeTtlSeconds: Math.floor(CHALLENGE_TTL_MS / 1000),
        sessionTtlSeconds: Math.floor(SESSION_TTL_MS / 1000),
        activeChallenges: challenges.size,
        activeSessions: sessions.size,
        allowedOrigins: Array.from(ALLOWED_ORIGINS),
        requireHybrid: REQUIRE_HYBRID,
        hybridEnrolled: hybridEnrollments.size,
        hybridScheme: HYBRID_CHALLENGE_SCHEME
      },
      origin
    );
    return;
  }

  if (req.method === "POST" && requestUrl.pathname === "/link/sessions") {
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }
    const now = Date.now();
    const dapp = body.dapp && typeof body.dapp === "object" ? body.dapp : {};
    const methods = Array.isArray(body.methods)
      ? body.methods.filter((value) => typeof value === "string" && LINK_ALLOWED_METHODS.has(value))
      : Array.from(LINK_ALLOWED_METHODS);
    const session = {
      id: randomUUID(),
      dappToken: randomBytes(32).toString("base64url"),
      walletToken: null,
      dapp: {
        name: typeof dapp.name === "string" && dapp.name.trim() ? dapp.name.trim() : "Citizen dApp",
        url: typeof dapp.url === "string" && dapp.url.trim() ? dapp.url.trim() : "unknown-url",
        icon: typeof dapp.icon === "string" ? dapp.icon : "",
      },
      methods,
      status: "waiting",
      account: null,
      reader: null,
      requests: new Map(),
      createdAt: now,
      expiresAt: now + LINK_TTL_MS,
      ipAddress,
    };
    linkSessions.set(session.id, session);
    appendAudit("link_session_created", { sessionId: session.id, dappUrl: session.dapp.url, ipAddress });
    writeJson(
      res,
      200,
      {
        sessionId: session.id,
        pairingUrl: `${pairingBaseUrl(req)}/pair/${session.id}`,
        dappToken: session.dappToken,
        methods,
        expiresAt: new Date(session.expiresAt).toISOString(),
      },
      origin,
    );
    return;
  }

  const pairMetaMatch = requestUrl.pathname.match(/^\/pair\/([0-9a-f-]{36})$/);
  if (req.method === "GET" && pairMetaMatch) {
    const session = linkSessions.get(pairMetaMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    writeJson(
      res,
      200,
      {
        sessionId: session.id,
        status: session.status,
        dapp: session.dapp,
        methods: session.methods,
        expiresAt: new Date(session.expiresAt).toISOString(),
      },
      origin,
    );
    return;
  }

  const linkApproveMatch = requestUrl.pathname.match(/^\/link\/sessions\/([0-9a-f-]{36})\/approve$/);
  if (req.method === "POST" && linkApproveMatch) {
    const session = linkSessions.get(linkApproveMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (session.status !== "waiting") {
      writeJson(res, 409, { error: `link session is already ${session.status}` }, origin);
      return;
    }
    if (Date.now() > session.expiresAt) {
      writeJson(res, 410, { error: "link session expired" }, origin);
      return;
    }
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }
    const account = body.account && typeof body.account === "object" ? body.account : {};
    const reader = body.reader && typeof body.reader === "object" ? body.reader : {};
    const address = normalizeCitizenAddress(account.address);
    const did = typeof account.did === "string" ? account.did.trim() : "";
    const publicKey = normalizeEd25519PublicKey(account.publicKey);
    const loginKeys = normalizeHybridPublicKey(account.loginPublicKeyHex);
    const loginKeyUnavailable = typeof account.loginPublicKeyUnavailable === "string"
      ? account.loginPublicKeyUnavailable.trim().slice(0, 240)
      : "";
    const readerDid = typeof reader.did === "string" ? reader.did.trim() : "";
    const readerX25519 = typeof reader.x25519PublicKeyHex === "string"
      ? reader.x25519PublicKeyHex.trim().toLowerCase()
      : "";
    const readerMlkem = typeof reader.mlkemPublicKeyHex === "string"
      ? reader.mlkemPublicKeyHex.trim().toLowerCase()
      : "";
    if (!address || !did || !publicKey) {
      writeJson(res, 422, { error: "account.address, account.did, and account.publicKey are required" }, origin);
      return;
    }
    if (loginKeys) {
      // The hybrid login key must belong to the identity it claims: its Ed25519
      // half has to match the account key and derive the account address.
      if (loginKeys.ed25519PublicKey !== publicKey) {
        writeJson(
          res,
          422,
          { error: "account.loginPublicKeyHex does not match account.publicKey" },
          origin,
        );
        return;
      }
      if (citizenAddressFromEd25519PublicKey(loginKeys.ed25519PublicKey) !== address) {
        writeJson(
          res,
          422,
          { error: "account.loginPublicKeyHex does not belong to account.address" },
          origin,
        );
        return;
      }
    }
    if (!readerDid || !/^[0-9a-f]{64}$/.test(readerX25519)) {
      writeJson(res, 422, { error: "reader.did and reader.x25519PublicKeyHex are required" }, origin);
      return;
    }
    session.walletToken = randomBytes(32).toString("base64url");
    session.account = {
      address,
      did,
      publicKey,
      loginPublicKeyHex: loginKeys?.publicKeyHex ?? null,
      loginPublicKeyUnavailable: loginKeyUnavailable || null,
    };
    if (loginKeyUnavailable) {
      appendAudit("login_key_unavailable", {
        sessionId: session.id,
        address,
        reason: loginKeyUnavailable,
        ipAddress,
      });
    }
    session.reader = { did: readerDid, x25519PublicKeyHex: readerX25519, mlkemPublicKeyHex: readerMlkem };
    session.status = "active";
    appendAudit("link_session_approved", { sessionId: session.id, address, ipAddress });
    writeJson(
      res,
      200,
      { walletToken: session.walletToken, expiresAt: new Date(session.expiresAt).toISOString() },
      origin,
    );
    return;
  }

  const linkStatusMatch = requestUrl.pathname.match(/^\/link\/sessions\/([0-9a-f-]{36})$/);
  if (req.method === "GET" && linkStatusMatch) {
    const session = linkSessions.get(linkStatusMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "dappToken")) {
      writeJson(res, 401, { error: "invalid dApp token" }, origin);
      return;
    }
    writeJson(
      res,
      200,
      {
        sessionId: session.id,
        status: session.status,
        dapp: session.dapp,
        methods: session.methods,
        account: session.account
          ? {
              address: session.account.address,
              did: session.account.did,
              publicKey: session.account.publicKey,
              loginPublicKeyHex: session.account.loginPublicKeyHex ?? null,
              loginPublicKeyUnavailable: session.account.loginPublicKeyUnavailable ?? null,
            }
          : null,
        expiresAt: new Date(session.expiresAt).toISOString(),
      },
      origin,
    );
    return;
  }

  const linkRequestsMatch = requestUrl.pathname.match(/^\/link\/sessions\/([0-9a-f-]{36})\/requests$/);
  if (req.method === "POST" && linkRequestsMatch) {
    const session = linkSessions.get(linkRequestsMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "dappToken")) {
      writeJson(res, 401, { error: "invalid dApp token" }, origin);
      return;
    }
    if (session.status !== "active") {
      writeJson(res, 409, { error: `link session is ${session.status}` }, origin);
      return;
    }
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }
    const method = typeof body.method === "string" ? body.method.trim() : "";
    if (!LINK_ALLOWED_METHODS.has(method)) {
      writeJson(res, 422, { error: `unsupported link method: ${method}` }, origin);
      return;
    }
    if (!session.methods.includes(method)) {
      writeJson(res, 403, { error: `method not approved for this session: ${method}` }, origin);
      return;
    }
    const now = Date.now();
    const requestEntry = {
      id: randomUUID(),
      method,
      params: Array.isArray(body.params) ? body.params : [],
      status: "pending",
      result: null,
      error: null,
      createdAt: now,
      expiresAt: Math.min(session.expiresAt, now + LINK_REQUEST_TTL_MS),
    };
    session.requests.set(requestEntry.id, requestEntry);
    appendAudit("link_request_created", { sessionId: session.id, requestId: requestEntry.id, method, ipAddress });
    writeJson(
      res,
      200,
      { requestId: requestEntry.id, expiresAt: new Date(requestEntry.expiresAt).toISOString() },
      origin,
    );
    return;
  }

  const linkPendingMatch = requestUrl.pathname.match(/^\/link\/sessions\/([0-9a-f-]{36})\/pending$/);
  if (req.method === "GET" && linkPendingMatch) {
    const session = linkSessions.get(linkPendingMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "walletToken")) {
      writeJson(res, 401, { error: "invalid wallet token" }, origin);
      return;
    }
    const now = Date.now();
    const pending = [];
    for (const requestEntry of session.requests.values()) {
      if (requestEntry.status !== "pending") continue;
      if (requestEntry.expiresAt <= now) {
        requestEntry.status = "expired";
        continue;
      }
      pending.push({ requestId: requestEntry.id, method: requestEntry.method, params: requestEntry.params });
    }
    writeJson(
      res,
      200,
      {
        requests: pending,
        status: session.status,
        dapp: session.dapp,
        expiresAt: new Date(session.expiresAt).toISOString(),
      },
      origin,
    );
    return;
  }

  const linkResultMatch = requestUrl.pathname.match(
    /^\/link\/sessions\/([0-9a-f-]{36})\/requests\/([0-9a-f-]{36})\/result$/,
  );
  if (req.method === "POST" && linkResultMatch) {
    const session = linkSessions.get(linkResultMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "walletToken")) {
      writeJson(res, 401, { error: "invalid wallet token" }, origin);
      return;
    }
    const requestEntry = session.requests.get(linkResultMatch[2]);
    if (!requestEntry) {
      writeJson(res, 404, { error: "unknown link request" }, origin);
      return;
    }
    if (requestEntry.status !== "pending") {
      writeJson(res, 409, { error: `link request is ${requestEntry.status}` }, origin);
      return;
    }
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }
    if (body.error) {
      requestEntry.status = "error";
      requestEntry.error = String(body.error);
    } else {
      requestEntry.status = "completed";
      requestEntry.result = body.result ?? null;
    }
    appendAudit("link_request_resolved", {
      sessionId: session.id,
      requestId: requestEntry.id,
      status: requestEntry.status,
      ipAddress,
    });
    writeJson(res, 200, { status: requestEntry.status }, origin);
    return;
  }

  const linkRequestStatusMatch = requestUrl.pathname.match(
    /^\/link\/sessions\/([0-9a-f-]{36})\/requests\/([0-9a-f-]{36})$/,
  );
  if (req.method === "GET" && linkRequestStatusMatch) {
    const session = linkSessions.get(linkRequestStatusMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "dappToken")) {
      writeJson(res, 401, { error: "invalid dApp token" }, origin);
      return;
    }
    const requestEntry = session.requests.get(linkRequestStatusMatch[2]);
    if (!requestEntry) {
      writeJson(res, 404, { error: "unknown link request" }, origin);
      return;
    }
    const waitSeconds = Math.min(Math.max(Number(requestUrl.searchParams.get("wait") ?? "0"), 0), 30);
    const deadline = Date.now() + waitSeconds * 1000;
    while (requestEntry.status === "pending" && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
    if (requestEntry.status === "pending" && requestEntry.expiresAt <= Date.now()) {
      requestEntry.status = "expired";
    }
    writeJson(
      res,
      200,
      {
        requestId: requestEntry.id,
        status: requestEntry.status,
        result: requestEntry.result,
        error: requestEntry.error,
      },
      origin,
    );
    return;
  }

  const linkDisconnectMatch = requestUrl.pathname.match(/^\/link\/sessions\/([0-9a-f-]{36})\/disconnect$/);
  if (req.method === "POST" && linkDisconnectMatch) {
    const session = linkSessions.get(linkDisconnectMatch[1]);
    if (!session) {
      writeJson(res, 404, { error: "unknown link session" }, origin);
      return;
    }
    if (!linkAuthorized(req, session, "dappToken") && !linkAuthorized(req, session, "walletToken")) {
      writeJson(res, 401, { error: "invalid link token" }, origin);
      return;
    }
    session.status = "disconnected";
    appendAudit("link_session_disconnected", { sessionId: session.id, ipAddress });
    writeJson(res, 200, { status: "disconnected" }, origin);
    return;
  }

  if (req.method === "POST" && requestUrl.pathname === "/auth/challenge") {
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }

    const scheme = typeof body.scheme === "string" ? body.scheme.trim().toLowerCase() : "";
    const hybridScheme = scheme === HYBRID_CHALLENGE_SCHEME;
    const citizenScheme = scheme === "citizen_ed25519" || hybridScheme;
    const wallet = citizenScheme
      ? normalizeCitizenAddress(body.address)
      : normalizeWallet(body.wallet);
    if (!wallet) {
      writeJson(
        res,
        422,
        {
          error: citizenScheme
            ? `address must be a ctzn:<40 hex> citizen address for scheme ${scheme || "citizen_ed25519"}`
            : "wallet must be a 0x-prefixed 20-byte hex address",
        },
        origin,
      );
      return;
    }
    let publicKey = null;
    if (hybridScheme) {
      const hybridKeys = normalizeHybridPublicKey(body.publicKey);
      if (!hybridKeys) {
        writeJson(
          res,
          422,
          { error: `publicKey must be ${HYBRID_PUBLIC_KEY_BYTES} bytes of hex (Ed25519 then ML-DSA-65)` },
          origin,
        );
        return;
      }
      const derivedAddress = citizenAddressFromEd25519PublicKey(hybridKeys.ed25519PublicKey);
      if (derivedAddress !== wallet) {
        writeJson(
          res,
          422,
          { error: "address does not match the Ed25519 half of the hybrid public key" },
          origin,
        );
        return;
      }
      const enrolled = hybridEnrollments.get(wallet);
      if (enrolled && enrolled.publicKeyHex !== hybridKeys.publicKeyHex) {
        writeJson(
          res,
          409,
          { error: "wallet already enrolled a different hybrid key; revoke it before rotating" },
          origin,
        );
        return;
      }
      publicKey = hybridKeys;
    } else if (citizenScheme) {
      publicKey = normalizeEd25519PublicKey(body.publicKey);
      if (!publicKey) {
        writeJson(res, 422, { error: "publicKey must be a 32-byte Ed25519 public key hex" }, origin);
        return;
      }
    }

    const now = Date.now();
    const challenge = {
      id: randomUUID(),
      wallet,
      scheme: hybridScheme ? HYBRID_CHALLENGE_SCHEME : citizenScheme ? "citizen_ed25519" : "evm",
      publicKey,
      domain: typeof body.domain === "string" && body.domain.trim() ? body.domain.trim() : "unknown-domain",
      uri: typeof body.uri === "string" && body.uri.trim() ? body.uri.trim() : "unknown-uri",
      network: normalizeNetwork(body.network),
      nonce: randomBytes(16).toString("hex"),
      message: "",
      createdAt: now,
      expiresAt: now + CHALLENGE_TTL_MS,
      consumed: false,
      verifyAttempts: 0,
      ipAddress
    };
    challenge.message = createAuthMessage(challenge);
    challenges.set(challenge.id, challenge);
    persistState();
    appendAudit("challenge_created", {
      challengeId: challenge.id,
      wallet: challenge.wallet,
      network: challenge.network,
      ipAddress
    });

    writeJson(
      res,
      200,
      {
        challengeId: challenge.id,
        wallet: challenge.wallet,
        scheme: challenge.scheme,
        domain: challenge.domain,
        uri: challenge.uri,
        network: challenge.network,
        nonce: challenge.nonce,
        message: challenge.message,
        typedData: createAuthTypedData(challenge),
        issuedAt: new Date(challenge.createdAt).toISOString(),
        expiresAt: new Date(challenge.expiresAt).toISOString()
      },
      origin
    );
    return;
  }

  if (req.method === "POST" && requestUrl.pathname === "/auth/verify") {
    const body = await parseBody(req);
    if (!body || typeof body !== "object") {
      writeJson(res, 400, { error: "invalid JSON body" }, origin);
      return;
    }

    const challengeId = typeof body.challengeId === "string" ? body.challengeId : "";
    const signature = typeof body.signature === "string" ? body.signature : "";
    const signatureMethod = typeof body.signatureMethod === "string"
      ? body.signatureMethod
      : "personal_sign";
    const storedChallenge = challenges.get(challengeId);
    const hybridScheme = storedChallenge?.scheme === HYBRID_CHALLENGE_SCHEME
      || body.scheme === HYBRID_CHALLENGE_SCHEME;
    const citizenScheme = hybridScheme
      || storedChallenge?.scheme === "citizen_ed25519"
      || body.scheme === "citizen_ed25519";
    const wallet = citizenScheme
      ? normalizeCitizenAddress(body.address)
      : normalizeWallet(body.wallet);

    if (!challengeId || !signature || !wallet) {
      writeJson(
        res,
        422,
        {
          error: citizenScheme
            ? "challengeId, address, and signature are required"
            : "challengeId, wallet, and signature are required",
        },
        origin,
      );
      return;
    }

    const challenge = storedChallenge;
    if (!challenge) {
      writeJson(res, 404, { error: "unknown auth challenge" }, origin);
      return;
    }
    if (challenge.consumed) {
      writeJson(res, 409, { error: "auth challenge already consumed" }, origin);
      return;
    }
    if (challenge.verifyAttempts >= MAX_VERIFY_ATTEMPTS) {
      appendAudit("verify_attempt_limit", { challengeId, wallet, ipAddress });
      writeJson(res, 429, { error: "challenge verify attempts exceeded" }, origin);
      return;
    }
    if (Date.now() > challenge.expiresAt) {
      writeJson(res, 410, { error: "auth challenge expired" }, origin);
      return;
    }
    if (wallet !== challenge.wallet) {
      challenge.verifyAttempts += 1;
      persistState();
      writeJson(res, 422, { error: "wallet mismatch for this challenge" }, origin);
      return;
    }

    // Once a wallet has enrolled a hybrid key, a classical signature from that
    // same address is no longer sufficient, even if it verifies.
    if (challenge.scheme !== HYBRID_CHALLENGE_SCHEME && classicalLoginRefused(challenge.wallet)) {
      appendAudit("classical_login_refused", {
        challengeId,
        wallet: challenge.wallet,
        scheme: challenge.scheme,
        policy: REQUIRE_HYBRID,
        ipAddress,
      });
      writeJson(
        res,
        403,
        {
          error: "hybrid login required for this wallet",
          scheme: HYBRID_CHALLENGE_SCHEME,
          policy: REQUIRE_HYBRID,
        },
        origin,
      );
      return;
    }

    let signatureValid;
    if (challenge.scheme === HYBRID_CHALLENGE_SCHEME) {
      if (!challenge.publicKey?.ed25519PublicKey || !challenge.publicKey?.mldsaPublicKey) {
        writeJson(res, 422, { error: "challenge is missing its hybrid public key" }, origin);
        return;
      }
      signatureValid = verifyHybridChallengeSignature(
        challenge.publicKey,
        challenge.message,
        signature,
      );
    } else if (challenge.scheme === "citizen_ed25519") {
      if (!challenge.publicKey) {
        writeJson(res, 422, { error: "challenge is missing its Ed25519 public key" }, origin);
        return;
      }
      signatureValid = verifyEd25519ChallengeSignature(
        challenge.publicKey,
        challenge.message,
        signature,
      );
    } else {
      let recovered;
      try {
        if (signatureMethod === "ctzn_signTypedData_v4") {
          const typedData = createAuthTypedData(challenge);
          const { domain, types, message } = typedData;
          recovered = verifyTypedData(domain, types, message, signature).toLowerCase();
        } else {
          recovered = verifyMessage(challenge.message, signature).toLowerCase();
        }
      } catch {
        challenge.verifyAttempts += 1;
        persistState();
        writeJson(res, 422, { error: "invalid signature payload" }, origin);
        return;
      }
      signatureValid = recovered === challenge.wallet;
    }
    if (!signatureValid) {
      challenge.verifyAttempts += 1;
      persistState();
      writeJson(res, 422, { error: "signature does not recover to challenge wallet" }, origin);
      return;
    }

    challenge.consumed = true;
    challenge.consumedAt = Date.now();

    // A verified hybrid login is also the enrolment: from now on the classical
    // scheme for this address is refused under the default policy.
    if (challenge.scheme === HYBRID_CHALLENGE_SCHEME && challenge.publicKey) {
      const alreadyEnrolled = hybridEnrollments.get(challenge.wallet);
      if (!alreadyEnrolled) {
        hybridEnrollments.set(challenge.wallet, {
          publicKeyHex: challenge.publicKey.publicKeyHex,
          ed25519PublicKey: challenge.publicKey.ed25519PublicKey,
          mldsaPublicKey: challenge.publicKey.mldsaPublicKey,
          enrolledAt: Date.now(),
        });
        appendAudit("hybrid_key_enrolled", {
          wallet: challenge.wallet,
          mldsaPublicKey: challenge.publicKey.mldsaPublicKey,
          ipAddress,
        });
      }
    }

    const session = {
      sessionId: randomUUID(),
      wallet: challenge.wallet,
      scheme: challenge.scheme,
      publicKey: challenge.scheme === "evm"
        ? null
        : challenge.scheme === HYBRID_CHALLENGE_SCHEME
          ? challenge.publicKey?.publicKeyHex ?? null
          : challenge.publicKey ?? null,
      network: challenge.network,
      issuedAt: Date.now(),
      expiresAt: Date.now() + SESSION_TTL_MS,
      revoked: false
    };
    sessions.set(session.sessionId, session);
    persistState();

    const token = createSessionToken(session);
    appendAudit("auth_success", {
      challengeId: challenge.id,
      sessionId: session.sessionId,
      wallet: session.wallet,
      ipAddress
    });

    writeJson(
      res,
      200,
      {
        status: "authenticated",
        token,
        session: {
          sessionId: session.sessionId,
          wallet: session.wallet,
          publicKey: session.publicKey ?? null,
          network: session.network,
          scheme: session.scheme ?? null,
          issuedAt: new Date(session.issuedAt).toISOString(),
          expiresAt: new Date(session.expiresAt).toISOString()
        }
      },
      origin
    );
    return;
  }

  if (req.method === "POST" && requestUrl.pathname === "/auth/session/verify") {
    const body = await parseBody(req);
    if (!body || typeof body !== "object" || typeof body.token !== "string") {
      writeJson(res, 422, { error: "token is required" }, origin);
      return;
    }
    const parsed = parseSessionToken(body.token);
    if (!parsed) {
      writeJson(res, 401, { error: "invalid session token" }, origin);
      return;
    }
    const session = sessions.get(parsed.sid);
    if (
      !session ||
      session.revoked ||
      session.expiresAt <= Date.now() ||
      (typeof parsed.exp === "number" && parsed.exp * 1000 <= Date.now())
    ) {
      writeJson(res, 401, { error: "session expired or revoked" }, origin);
      return;
    }
    writeJson(
      res,
      200,
      {
        status: "active",
        session: {
          sessionId: session.sessionId,
          wallet: session.wallet,
          publicKey: session.publicKey ?? null,
          network: session.network,
          scheme: session.scheme ?? null,
          issuedAt: new Date(session.issuedAt).toISOString(),
          expiresAt: new Date(session.expiresAt).toISOString()
        }
      },
      origin
    );
    return;
  }

  if (req.method === "POST" && requestUrl.pathname === "/auth/session/revoke") {
    const body = await parseBody(req);
    if (!body || typeof body !== "object" || typeof body.token !== "string") {
      writeJson(res, 422, { error: "token is required" }, origin);
      return;
    }
    const parsed = parseSessionToken(body.token);
    if (!parsed) {
      writeJson(res, 401, { error: "invalid session token" }, origin);
      return;
    }
    const session = sessions.get(parsed.sid);
    if (!session) {
      writeJson(res, 404, { error: "session not found" }, origin);
      return;
    }
    session.revoked = true;
    session.revokedAt = Date.now();
    persistState();
    appendAudit("session_revoked", { sessionId: session.sessionId, wallet: session.wallet, ipAddress });
    writeJson(res, 200, { status: "revoked", sessionId: session.sessionId }, origin);
    return;
  }

  writeJson(res, 404, { error: "not found" }, origin);
});

server.listen(PORT, () => {
  appendAudit("server_started", {
    port: PORT,
    allowedOrigins: Array.from(ALLOWED_ORIGINS),
    challengeTtlMs: CHALLENGE_TTL_MS,
    sessionTtlMs: SESSION_TTL_MS,
    activeSigningKid: activeSigningKey.kid
  });
  console.log(`citizen-wallet-auth-backend listening on http://127.0.0.1:${PORT}`);
});
