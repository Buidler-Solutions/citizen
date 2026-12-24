// Citizen Auth service: the relying party side of the protocol, end to end
// post-quantum. It issues a challenge, verifies the wallet's hybrid signature,
// and mints a session token that is itself hybrid-signed by the service's key.
// There is no classical token path: a client that cannot verify ML-DSA cannot
// consume this service, which is the point.
//
// Reference implementation, not a hardened deployment: state is in memory, keys
// are generated at startup, and there is no rate limiting or persistence.

import { createServer } from "node:http";
import { randomBytes } from "node:crypto";

import {
  AUTH_SIGNING_DOMAIN,
  issueChallenge,
  MemoryChallengeStore,
  verifyAuthResponse
} from "../../dist/esm/auth.js";
import { hybridPublicKeys, signHybrid } from "../../dist/esm/pqsign.js";

export const SESSION_SIGNING_DOMAIN = "citizen.auth.session.v1";
const SESSION_TTL_SECS = 3600;
const CODE_TTL_MS = 60_000;

function base64UrlEncode(bytes) {
  return Buffer.from(bytes).toString("base64url");
}

function text(value) {
  return new TextEncoder().encode(value);
}

async function readBody(req) {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}

export async function createAuthService({
  issuer = "did:key:hybrid-ed25519-mldsa65:service",
  keyring,
  now = () => Date.now(),
  // Exact-match allowlist of relying-party origins. Empty means "allow any",
  // which is only acceptable on a loopback dev box: a public service must be
  // configured with the clients it serves.
  allowedClients = [],
  // Authorization, not authentication: which wallet identities this relying
  // party accepts. Empty means "any verified wallet", which is only right for
  // an open demo. A closed deployment passes an allowlist, and a KYC service
  // should check the Citizen registry or a KYC credential instead.
  allowedDids = [],
  // Optional policy hook, called with the verified DID. Return false to deny.
  authorizeDid = null,
  // Fixed-window requests per source address per minute.
  rateLimitPerMinute = 60
} = {}) {
  const challenges = new MemoryChallengeStore();
  const codes = new Map();
  const windows = new Map();

  function clientAllowed(client) {
    if (!client) return false;
    if (allowedClients.length === 0) return true;
    return allowedClients.includes(client);
  }

  function didAllowed(did) {
    if (Array.isArray(allowedDids) && allowedDids.length > 0 && !allowedDids.includes(did)) {
      return false;
    }
    if (typeof authorizeDid === "function" && authorizeDid(did) !== true) return false;
    return true;
  }

  function withinRateLimit(address) {
    const minute = Math.floor(now() / 60_000);
    const entry = windows.get(address);
    if (!entry || entry.minute !== minute) {
      windows.set(address, { minute, count: 1 });
      return true;
    }
    if (entry.count >= rateLimitPerMinute) return false;
    entry.count += 1;
    return true;
  }
  const issuerKeys = hybridPublicKeys(keyring);

  async function sessionToken({ client, did, authTime }) {
    const issued = Math.floor(now() / 1000);
    const claims = {
      iss: issuer,
      aud: client,
      sub: did,
      did,
      auth_time: Math.floor(authTime / 1000),
      iat: issued,
      exp: issued + SESSION_TTL_SECS,
      acr: "urn:citizen:auth:pq"
    };
    const payload = base64UrlEncode(text(JSON.stringify(claims)));
    const signature = signHybrid({
      keyring,
      domain: SESSION_SIGNING_DOMAIN,
      message: payload
    });
    return `${payload}.${signature}`;
  }

  function purgeCodes() {
    for (const [code, entry] of codes) {
      if (now() > entry.expiresAt) codes.delete(code);
    }
  }

  async function handle(req, res) {
    const url = new URL(req.url, "http://127.0.0.1");
    const json = (status, value) => {
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify(value));
    };
    const address = req.socket.remoteAddress ?? "unknown";
    if (!withinRateLimit(address)) return json(429, { error: "too many requests" });

    // The issuer's hybrid public key, so relying parties verify sessions
    // themselves. Published as keys, not algorithms: a client without ML-DSA
    // support simply cannot participate.
    if (req.method === "GET" && url.pathname === "/keys") {
      return json(200, {
        issuer,
        did: issuerKeys.did,
        ed25519_public_key_hex: issuerKeys.ed25519PublicKeyHex,
        mldsa_public_key_hex: issuerKeys.mldsaPublicKeyHex,
        session_domain: SESSION_SIGNING_DOMAIN,
        assert: "urn:citizen:auth:pq"
      });
    }

    if (req.method === "GET" && url.pathname === "/authorize") {
      const client = url.searchParams.get("client_id");
      const redirect = url.searchParams.get("redirect_uri");
      const state = url.searchParams.get("state") ?? "";
      if (!client || !redirect) return json(400, { error: "client_id and redirect_uri required" });
      if (!clientAllowed(client)) return json(403, { error: "client is not allowed" });
      const request = issueChallenge({ origin: client, now: now() });
      challenges.put(request);
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      res.end(`<!doctype html><title>Citizen Auth</title>
<h1>Approve with the Citizen wallet</h1>
<p>Sign in to <strong>${request.origin}</strong>. The wallet must show this origin.</p>
<script type="application/json" id="challenge">${JSON.stringify(request)}</script>
<form method="post" action="/approve">
  <input type="hidden" name="client_id" value="${client}">
  <input type="hidden" name="redirect_uri" value="${redirect}">
  <input type="hidden" name="state" value="${state}">
  <textarea name="response" rows="8" cols="80" placeholder="paste the AuthResponse JSON"></textarea>
  <button type="submit">Approve</button>
</form>`);
      purgeCodes();
      return;
    }

    if (req.method === "POST" && url.pathname === "/approve") {
      const body = new URLSearchParams(await readBody(req));
      const client = body.get("client_id") ?? "";
      const redirect = body.get("redirect_uri") ?? "";
      const state = body.get("state") ?? "";
      let response;
      try {
        response = JSON.parse(body.get("response") ?? "");
      } catch {
        return json(400, { error: "invalid sign-in" });
      }
      if (!clientAllowed(client)) return json(403, { error: "client is not allowed" });
      const request = challenges.consume(response.origin ?? client, response.challenge ?? "", now());
      if (!request) return json(400, { error: "invalid sign-in" });
      try {
        const verified = verifyAuthResponse({ request, response, now: now() });
        if (!didAllowed(verified.did)) return json(403, { error: "wallet is not authorized" });
        const code = base64UrlEncode(randomBytes(24));
        codes.set(code, {
          client,
          did: verified.did,
          authTime: request.issued_at_ms,
          expiresAt: now() + CODE_TTL_MS
        });
        const location = new URL(redirect);
        location.searchParams.set("code", code);
        if (state) location.searchParams.set("state", state);
        res.writeHead(302, { location: location.toString() });
        res.end();
      } catch {
        json(400, { error: "invalid sign-in" });
      }
      return;
    }

    if (req.method === "POST" && url.pathname === "/token") {
      const body = new URLSearchParams(await readBody(req));
      const code = body.get("code") ?? "";
      const entry = codes.get(code);
      codes.delete(code);
      if (!entry || now() > entry.expiresAt) return json(400, { error: "invalid_grant" });
      if (body.get("client_id") && body.get("client_id") !== entry.client) {
        return json(400, { error: "invalid_grant" });
      }
      const token = await sessionToken(entry);
      return json(200, { session_token: token, token_type: "CitizenAuth-PQ", expires_in: SESSION_TTL_SECS });
    }

    json(404, { error: "not found" });
  }

  return { server: createServer((req, res) => void handle(req, res)), challenges, codes };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const { hybridKeyringFromSeeds } = await import("../../dist/esm/pqsign.js");
  const seed = process.env.AUTH_SERVICE_SEED ?? randomBytes(32).toString("hex");
  const keyring = hybridKeyringFromSeeds({ ed25519SeedHex: seed, mldsaSeedHex: seed });
  const port = Number(process.env.PORT ?? 8080);
  const issuer = process.env.ISSUER ?? `http://127.0.0.1:${port}`;
  const csv = (value) =>
    (value ?? "")
      .split(",")
      .map((entry) => entry.trim())
      .filter(Boolean);
  const allowedClients = csv(process.env.AUTH_CLIENTS);
  const allowedDids = csv(process.env.AUTH_DIDS);
  const { server } = await createAuthService({ issuer, keyring, allowedClients, allowedDids });
  server.listen(port, "127.0.0.1", () => {
    console.log(`[auth] issuer ${issuer}, keys ${issuer}/keys`);
  });
}
