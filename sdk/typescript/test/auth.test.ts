// @ts-nocheck
import { test } from "node:test";
import assert from "node:assert/strict";

import {
  AUTH_CHALLENGE_FORMAT,
  AUTH_RESPONSE_FORMAT,
  AUTH_SIGNING_DOMAIN,
  authMessage,
  issueChallenge,
  MemoryChallengeStore,
  mintSessionToken,
  normalizeOrigin,
  publicKeysFromDid,
  verifyAuthResponse,
  verifySessionToken,
  type AuthChallengeResponse
} from "../dist/esm/auth.js";
import {
  hybridKeyringFromSeeds,
  hybridPublicKeys,
  signHybrid,
  type HybridSigningKeyring
} from "../dist/esm/pqsign.js";

const ORIGIN = "https://app.example.gov";
const OTHER_ORIGIN = "https://evil.example.net";
const seed = "11".repeat(32);

function keyring(): HybridSigningKeyring {
  return hybridKeyringFromSeeds({ ed25519SeedHex: seed, mldsaSeedHex: seed });
}

function fixedRandom(): Uint8Array {
  return new Uint8Array(32).fill(7);
}

function signFor(origin: string, challenge: string, ring = keyring()): string {
  return signHybrid({
    keyring: ring,
    domain: AUTH_SIGNING_DOMAIN,
    message: authMessage(origin, challenge)
  });
}

function responseFor({
  origin = ORIGIN,
  challenge,
  ring = keyring()
}: {
  origin?: string;
  challenge: string;
  ring?: HybridSigningKeyring;
}): AuthChallengeResponse {
  return {
    format: AUTH_RESPONSE_FORMAT,
    wallet_did: hybridPublicKeys(ring).did,
    challenge,
    origin,
    signature: signFor(origin, challenge, ring)
  };
}

test("origins normalize to one canonical spelling", () => {
  assert.equal(normalizeOrigin("HTTPS://App.Example.GOV/"), "https://app.example.gov");
  assert.equal(normalizeOrigin("https://app.example.gov:443"), "https://app.example.gov");
  assert.equal(normalizeOrigin("http://localhost:8080"), "http://localhost:8080");
  assert.throws(() => normalizeOrigin("https://app.example.gov/login"));
  assert.throws(() => normalizeOrigin("ftp://app.example.gov"));
});

test("a fresh challenge verifies with the signing wallet", () => {
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000 });
  const verified = verifyAuthResponse({
    request,
    response: responseFor({ challenge: request.challenge }),
    now: 1_500
  });
  assert.equal(verified.origin, ORIGIN);
  assert.equal(verified.challenge, request.challenge);
  assert.equal(verified.did, hybridPublicKeys(keyring()).did);
});

test("a signature for one origin cannot verify for another", () => {
  const request = issueChallenge({ origin: OTHER_ORIGIN, random: fixedRandom, now: 1_000 });
  const signedForOurOrigin = responseFor({ origin: ORIGIN, challenge: request.challenge });
  assert.throws(
    () => verifyAuthResponse({ request, response: signedForOurOrigin, now: 1_500 }),
    /invalid sign-in/,
    "the origin field and the signed preimage must agree"
  );

  const swappedField = { ...responseFor({ challenge: request.challenge }), origin: OTHER_ORIGIN };
  assert.throws(() => verifyAuthResponse({ request, response: swappedField, now: 1_500 }));
});

test("a challenge from someone else is refused", () => {
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000, ttlMs: 1000 });
  const foreign = issueChallenge({
    origin: ORIGIN,
    random: () => new Uint8Array(32).fill(9),
    now: 1_000
  });
  const response = responseFor({ challenge: foreign.challenge });
  assert.throws(() => verifyAuthResponse({ request, response, now: 1_500 }));
});

test("an expired challenge is refused", () => {
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000, ttlMs: 1000 });
  const response = responseFor({ challenge: request.challenge });
  assert.throws(() => verifyAuthResponse({ request, response, now: 2_001 }));
});

test("a foreign wallet cannot sign for this DID", () => {
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000 });
  const other = hybridKeyringFromSeeds({
    ed25519SeedHex: "22".repeat(32),
    mldsaSeedHex: "22".repeat(32)
  });
  const response = responseFor({ challenge: request.challenge, ring: other });
  const claimed = { ...response, wallet_did: hybridPublicKeys(keyring()).did };
  assert.throws(() => verifyAuthResponse({ request, response: claimed, now: 1_500 }));
});

test("challenges are single use even before verification fails", () => {
  const store = new MemoryChallengeStore();
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000 });
  store.put(request);
  assert.ok(store.consume(ORIGIN, request.challenge, 1_500));
  assert.equal(store.consume(ORIGIN, request.challenge, 1_500), null);
});

test("the response format is pinned", () => {
  const request = issueChallenge({ origin: ORIGIN, random: fixedRandom, now: 1_000 });
  const response = { ...responseFor({ challenge: request.challenge }), format: AUTH_CHALLENGE_FORMAT };
  assert.throws(() => verifyAuthResponse({ request, response, now: 1_500 }));
});

test("session tokens round trip and reject tampering", async () => {
  const secret = new Uint8Array(32).fill(3);
  const did = hybridPublicKeys(keyring()).did;
  const token = await mintSessionToken({ secret, did, origin: ORIGIN, now: 1_000, ttlMs: 60_000 });
  const claims = await verifySessionToken({ secret, token, now: 1_500 });
  assert.equal(claims.did, did);
  assert.equal(claims.origin, ORIGIN);

  await assert.rejects(() => verifySessionToken({ secret, token, now: 61_001 }), /invalid session/);
  const [payload, signature] = token.split(".");
  const forged = `${payload}.${signature.slice(0, -2)}xx`;
  await assert.rejects(() => verifySessionToken({ secret, token: forged, now: 1_500 }));
});

test("the DID parser refuses malformed identities", () => {
  assert.throws(() => publicKeysFromDid("did:web:example.com"));
  assert.throws(() => publicKeysFromDid(`did:key:hybrid-ed25519-mldsa65:${"ab".repeat(10)}`));
});
