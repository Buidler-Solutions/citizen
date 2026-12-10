import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, createPrivateKey, sign as signWithKey } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { ed25519 } from "@noble/curves/ed25519.js";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";

const SERVER_PATH = fileURLToPath(new URL("../src/server.js", import.meta.url));
const HYBRID_LABEL = "hybrid-ed25519-mldsa65";
const HYBRID_SCHEME = "citizen_hybrid_ed25519_mldsa65";
const LOGIN_DOMAIN = "citizen.login.v1";

function toHex(bytes) {
  return Buffer.from(bytes).toString("hex");
}

function freePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.unref();
    probe.on("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

function citizenAddressFromEd25519(publicKeyBytes) {
  const digest = createHash("sha256").update(Buffer.from(publicKeyBytes)).digest("hex");
  return `ctzn:${digest.slice(0, 40)}`;
}

function hybridPreimage(message) {
  return Buffer.concat([
    Buffer.from(LOGIN_DOMAIN, "utf8"),
    Buffer.from([0]),
    Buffer.from(HYBRID_LABEL, "utf8"),
    Buffer.from([0]),
    Buffer.from(message, "utf8"),
  ]);
}

function ed25519NodePrivateKey(seed) {
  const pkcs8Prefix = Buffer.from("302e020100300506032b657004220420", "hex");
  return createPrivateKey({
    key: Buffer.concat([pkcs8Prefix, Buffer.from(seed)]),
    format: "der",
    type: "pkcs8",
  });
}

function classicalSignature(message, seed) {
  return signWithKey(null, Buffer.from(message, "utf8"), ed25519NodePrivateKey(seed)).toString("hex");
}

async function startRelay(extraEnv = {}) {
  const port = await freePort();
  const workingDirectory = mkdtempSync(path.join(tmpdir(), "citizen-auth-test-"));
  const child = spawn(process.execPath, [SERVER_PATH], {
    cwd: workingDirectory,
    env: {
      ...process.env,
      NODE_ENV: "test",
      PORT: String(port),
      AUTH_SESSION_SECRET: "test-secret-that-is-long-enough-for-the-policy",
      AUTH_RATE_LIMIT_MAX: "1000",
      ...extraEnv,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });

  let stderr = "";
  child.stderr.on("data", (chunk) => {
    stderr += chunk.toString();
  });

  const baseUrl = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`${baseUrl}/health`);
      if (response.ok) {
        return {
          baseUrl,
          workingDirectory,
          stderr: () => stderr,
          stop: () => {
            child.kill("SIGKILL");
            rmSync(workingDirectory, { recursive: true, force: true });
          },
        };
      }
    } catch {
      // not listening yet
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  child.kill("SIGKILL");
  throw new Error(`relay did not start: ${stderr}`);
}

async function postJson(baseUrl, pathname, body) {
  const response = await fetch(`${baseUrl}${pathname}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  return { status: response.status, body: await response.json() };
}

async function readAudit(workingDirectory) {
  const auditPath = path.join(workingDirectory, "data", "wallet-auth-audit.log");
  for (let attempt = 0; attempt < 20; attempt += 1) {
    if (existsSync(auditPath)) return readFileSync(auditPath, "utf8");
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return "";
}

async function requestChallenge(baseUrl, payload) {
  const result = await postJson(baseUrl, "/auth/challenge", payload);
  assert.equal(result.status, 200, `challenge failed: ${JSON.stringify(result.body)}`);
  return {
    id: result.body.challengeId,
    message: result.body.message,
    scheme: result.body.scheme,
  };
}

function hybridKeysFor(seedByte) {
  const ed25519Seed = new Uint8Array(32).fill(seedByte);
  const ed25519PublicKey = ed25519.getPublicKey(ed25519Seed);
  const mldsaKeypair = ml_dsa65.keygen(new Uint8Array(32).fill(seedByte + 1));
  return {
    ed25519Seed,
    ed25519PublicKey,
    mldsaKeypair,
    publicKeyHex: `${toHex(ed25519PublicKey)}${toHex(mldsaKeypair.publicKey)}`,
    address: citizenAddressFromEd25519(ed25519PublicKey),
  };
}

function signHybrid(keys, message) {
  const preimage = hybridPreimage(message);
  const ed25519Signature = ed25519.sign(preimage, keys.ed25519Seed);
  const mldsaSignature = ml_dsa65.sign(preimage, keys.mldsaKeypair.secretKey);
  return `${HYBRID_LABEL}:${toHex(ed25519Signature)}${toHex(mldsaSignature)}`;
}

async function enrollHybrid(relay, keys) {
  const challenge = await requestChallenge(relay.baseUrl, {
    scheme: HYBRID_SCHEME,
    address: keys.address,
    publicKey: keys.publicKeyHex,
  });
  const verified = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: challenge.id,
    address: keys.address,
    signature: signHybrid(keys, challenge.message),
  });
  assert.equal(verified.status, 200, JSON.stringify(verified.body));
  return verified.body;
}

test("hybrid challenge verifies both signature halves and enrols the key", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const keys = hybridKeysFor(3);

  const session = await enrollHybrid(relay, keys);
  assert.equal(session.status, "authenticated");
  assert.equal(session.session.wallet, keys.address);
  assert.equal(session.session.scheme, HYBRID_SCHEME);

  const health = await (await fetch(`${relay.baseUrl}/health`)).json();
  assert.equal(health.requireHybrid, "enrolled");
  assert.equal(health.hybridEnrolled, 1);
});

test("a tampered ML-DSA-65 half is rejected", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const keys = hybridKeysFor(5);

  const challenge = await requestChallenge(relay.baseUrl, {
    scheme: HYBRID_SCHEME,
    address: keys.address,
    publicKey: keys.publicKeyHex,
  });

  const prefix = `${HYBRID_LABEL}:`;
  const signature = signHybrid(keys, challenge.message);
  const bytes = Buffer.from(signature.slice(prefix.length), "hex");
  bytes[bytes.length - 1] ^= 0xff;

  const verified = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: challenge.id,
    address: keys.address,
    signature: `${prefix}${bytes.toString("hex")}`,
  });
  assert.equal(verified.status, 422, JSON.stringify(verified.body));
});

test("address must match the Ed25519 half of the hybrid key", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const keys = hybridKeysFor(7);
  const other = hybridKeysFor(9);

  const result = await postJson(relay.baseUrl, "/auth/challenge", {
    scheme: HYBRID_SCHEME,
    address: other.address,
    publicKey: keys.publicKeyHex,
  });
  assert.equal(result.status, 422);
  assert.match(result.body.error, /does not match/);
});

test("classical Ed25519 login is refused once the wallet enrolled a hybrid key", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const keys = hybridKeysFor(11);

  await enrollHybrid(relay, keys);

  const classicalChallenge = await requestChallenge(relay.baseUrl, {
    scheme: "citizen_ed25519",
    address: keys.address,
    publicKey: toHex(keys.ed25519PublicKey),
  });

  const refused = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: classicalChallenge.id,
    address: keys.address,
    signature: classicalSignature(classicalChallenge.message, keys.ed25519Seed),
  });
  assert.equal(refused.status, 403, JSON.stringify(refused.body));
  assert.equal(refused.body.error, "hybrid login required for this wallet");
  assert.equal(refused.body.policy, "enrolled");
});

test("classical login still works before any enrolment", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const keys = hybridKeysFor(13);

  const challenge = await requestChallenge(relay.baseUrl, {
    scheme: "citizen_ed25519",
    address: keys.address,
    publicKey: toHex(keys.ed25519PublicKey),
  });
  const verified = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: challenge.id,
    address: keys.address,
    signature: classicalSignature(challenge.message, keys.ed25519Seed),
  });
  assert.equal(verified.status, 200, JSON.stringify(verified.body));
});

test("policy off keeps classical logins working after enrolment", async (t) => {
  const relay = await startRelay({ AUTH_REQUIRE_HYBRID: "off" });
  t.after(() => relay.stop());
  const keys = hybridKeysFor(21);

  await enrollHybrid(relay, keys);

  const challenge = await requestChallenge(relay.baseUrl, {
    scheme: "citizen_ed25519",
    address: keys.address,
    publicKey: toHex(keys.ed25519PublicKey),
  });
  const verified = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: challenge.id,
    address: keys.address,
    signature: classicalSignature(challenge.message, keys.ed25519Seed),
  });
  assert.equal(verified.status, 200, JSON.stringify(verified.body));
});

test("policy always refuses classical logins for wallets with no enrolment", async (t) => {
  const relay = await startRelay({ AUTH_REQUIRE_HYBRID: "always" });
  t.after(() => relay.stop());
  const keys = hybridKeysFor(31);

  const challenge = await requestChallenge(relay.baseUrl, {
    scheme: "citizen_ed25519",
    address: keys.address,
    publicKey: toHex(keys.ed25519PublicKey),
  });
  const refused = await postJson(relay.baseUrl, "/auth/verify", {
    challengeId: challenge.id,
    address: keys.address,
    signature: classicalSignature(challenge.message, keys.ed25519Seed),
  });
  assert.equal(refused.status, 403, JSON.stringify(refused.body));
  assert.equal(refused.body.policy, "always");
});

function pairingKeys(seedByte) {
  const keys = hybridKeysFor(seedByte);
  return {
    keys,
    account: {
      address: keys.address,
      did: `did:key:ed25519:${toHex(keys.ed25519PublicKey)}`,
      publicKey: toHex(keys.ed25519PublicKey),
    },
    reader: {
      did: `did:key:x25519:${"aa".repeat(32)}`,
      x25519PublicKeyHex: "bb".repeat(32),
      mlkemPublicKeyHex: "cc".repeat(1184),
    },
  };
}

async function createLinkSession(baseUrl) {
  const response = await fetch(`${baseUrl}/link/sessions`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ dapp: { name: "test" }, methods: ["ctzn_signAuthChallenge"] }),
  });
  assert.equal(response.status, 200);
  return response.json();
}

test("pairing records the hybrid login key for the dApp", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const { keys, account, reader } = pairingKeys(41);

  const session = await createLinkSession(relay.baseUrl);
  const approved = await postJson(
    relay.baseUrl,
    `/link/sessions/${session.sessionId}/approve`,
    { account: { ...account, loginPublicKeyHex: keys.publicKeyHex }, reader },
  );
  assert.equal(approved.status, 200, JSON.stringify(approved.body));

  const status = await fetch(`${relay.baseUrl}/link/sessions/${session.sessionId}`, {
    headers: { authorization: `Bearer ${session.dappToken}` },
  });
  const body = await status.json();
  assert.equal(body.account.loginPublicKeyHex, keys.publicKeyHex);
});

test("pairing rejects a login key that does not belong to the account", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const { account, reader } = pairingKeys(43);
  const other = hybridKeysFor(45);

  const session = await createLinkSession(relay.baseUrl);
  const approved = await postJson(
    relay.baseUrl,
    `/link/sessions/${session.sessionId}/approve`,
    { account: { ...account, loginPublicKeyHex: other.publicKeyHex }, reader },
  );
  assert.equal(approved.status, 422, JSON.stringify(approved.body));
  assert.match(approved.body.error, /does not match/);
});

test("pairing records why a wallet could not offer a post-quantum key", async (t) => {
  const relay = await startRelay();
  t.after(() => relay.stop());
  const { account, reader } = pairingKeys(47);

  const session = await createLinkSession(relay.baseUrl);
  const approved = await postJson(
    relay.baseUrl,
    `/link/sessions/${session.sessionId}/approve`,
    {
      account: {
        ...account,
        loginPublicKeyUnavailable: "PqWrapException(-1): citizen-pq-wasm has no memory export",
      },
      reader,
    },
  );
  assert.equal(approved.status, 200, JSON.stringify(approved.body));

  const status = await fetch(`${relay.baseUrl}/link/sessions/${session.sessionId}`, {
    headers: { authorization: `Bearer ${session.dappToken}` },
  });
  const body = await status.json();
  assert.equal(body.account.loginPublicKeyHex, null);
  assert.match(body.account.loginPublicKeyUnavailable, /no memory export/);

  const audit = await readAudit(relay.workingDirectory);
  assert.ok(
    audit.includes("\"event\":\"login_key_unavailable\""),
    "expected an audit entry for the unavailable login key",
  );
});
