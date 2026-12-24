// @ts-nocheck
// End-to-end PQ smoke test: authorize, sign with the wallet SDK, approve, redeem,
// then verify the hybrid-signed session token with the issuer's published keys.
import assert from "node:assert/strict";
import test from "node:test";

import { createAuthService, SESSION_SIGNING_DOMAIN } from "../examples/auth-service/server.mjs";
import {
  hybridKeyringFromSeeds,
  hybridPublicKeys,
  signHybrid,
  verifyHybrid
} from "../dist/esm/pqsign.js";
import { authMessage, AUTH_RESPONSE_FORMAT, AUTH_SIGNING_DOMAIN } from "../dist/esm/auth.js";

const CLIENT = "https://app.example.gov";
const REDIRECT = "https://app.example.gov/callback";
const WALLET_SEED = "11".repeat(32);
const SERVICE_SEED = "33".repeat(32);

function walletRing() {
  return hybridKeyringFromSeeds({ ed25519SeedHex: WALLET_SEED, mldsaSeedHex: WALLET_SEED });
}

function signResponse(request) {
  const ring = walletRing();
  return {
    format: AUTH_RESPONSE_FORMAT,
    wallet_did: hybridPublicKeys(ring).did,
    challenge: request.challenge,
    origin: request.origin,
    signature: signHybrid({
      keyring: ring,
      domain: AUTH_SIGNING_DOMAIN,
      message: authMessage(request.origin, request.challenge)
    })
  };
}

async function startService() {
  const keyring = hybridKeyringFromSeeds({
    ed25519SeedHex: SERVICE_SEED,
    mldsaSeedHex: SERVICE_SEED
  });
  const { server } = await createAuthService({ issuer: "https://auth.example.gov", keyring });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  return { server, base: `http://127.0.0.1:${port}` };
}

async function challengeFrom(base) {
  const page = await (
    await fetch(
      `${base}/authorize?client_id=${encodeURIComponent(CLIENT)}&redirect_uri=${encodeURIComponent(REDIRECT)}&state=s1`
    )
  ).text();
  const match = page.match(/<script type="application\/json" id="challenge">([\s\S]*?)<\/script>/);
  assert.ok(match, "the approval page must embed the challenge");
  return JSON.parse(match[1]);
}

async function approve(base, request, response) {
  return fetch(`${base}/approve`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({
      client_id: request.origin,
      redirect_uri: REDIRECT,
      state: "s1",
      response: JSON.stringify(response)
    }),
    redirect: "manual"
  });
}

test("the session token is a hybrid signature the relying party verifies itself", async () => {
  const { server, base } = await startService();
  try {
    const keys = await (await fetch(`${base}/keys`)).json();
    assert.equal(keys.session_domain, SESSION_SIGNING_DOMAIN);
    assert.equal(keys.assert, "urn:citizen:auth:pq");

    const request = await challengeFrom(base);
    const approveResponse = await approve(base, request, signResponse(request));
    assert.equal(approveResponse.status, 302);
    const code = new URL(approveResponse.headers.get("location")).searchParams.get("code");

    const issued = await (
      await fetch(`${base}/token`, {
        method: "POST",
        headers: { "content-type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({ code, client_id: CLIENT })
      })
    ).json();
    assert.equal(issued.token_type, "CitizenAuth-PQ");
    const [payload, signature] = issued.session_token.split(".");
    assert.ok(signature.startsWith("hybrid-ed25519-mldsa65:"), "the session must be hybrid-signed");

    // Verify exactly as an adopting web app would: no classical algorithm.
    verifyHybrid({
      publicKeys: {
        ed25519PublicKeyHex: keys.ed25519_public_key_hex,
        mldsaPublicKeyHex: keys.mldsa_public_key_hex
      },
      domain: keys.session_domain,
      message: payload,
      signature
    });

    const claims = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
    assert.equal(claims.acr, "urn:citizen:auth:pq");
    assert.equal(claims.aud, CLIENT);
    assert.match(claims.did, /^did:key:hybrid-ed25519-mldsa65:/);
    assert.equal(claims.sub, claims.did);
  } finally {
    server.close();
  }
});

test("an origin swap cannot mint a session and a code redeems once", async () => {
  const { server, base } = await startService();
  try {
    const request = await challengeFrom(base);
    const forged = { ...signResponse(request), origin: "https://evil.example.net" };
    const refused = await approve(base, request, forged);
    assert.equal(refused.status, 400);

    const ok = await approve(base, request, signResponse(request));
    const code = new URL(ok.headers.get("location")).searchParams.get("code");
    const redeem = () =>
      fetch(`${base}/token`, {
        method: "POST",
        headers: { "content-type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({ code })
      });
    assert.equal((await redeem()).status, 200);
    assert.equal((await redeem()).status, 400, "a code must redeem once");
  } finally {
    server.close();
  }
});

test("a verified wallet outside the allowlist is refused by authorization", async () => {
  const keyring = hybridKeyringFromSeeds({
    ed25519SeedHex: SERVICE_SEED,
    mldsaSeedHex: SERVICE_SEED
  });
  const { server } = await createAuthService({
    issuer: "https://auth.example.gov",
    keyring,
    allowedDids: ["did:key:hybrid-ed25519-mldsa65:someone-else"]
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const request = await challengeFrom(base);
    const response = await approve(base, request, signResponse(request));
    assert.equal(response.status, 403, "authentication succeeded, authorization must deny");
  } finally {
    server.close();
  }
});
