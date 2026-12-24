#!/usr/bin/env node
/**
 * Round-trip smoke for the certificate app.
 *
 *   1. health (app + chain node)
 *   2. E2E submit + authorized-reader private-key decrypt (fields + PDF)
 *   3. wallet auth: challenge -> ed25519 signature -> session
 *      - non-admin wallet rejected from admin APIs
 *      - admin wallet issues a certificate addressed to a user's wallet reader
 *      - user queries /api/my/certificates and decrypts fields + PDF
 *   4. admin grants an additional decryptor: re-sealed amendment entry,
 *      second wallet sees + decrypts, superseded original hidden but kept
 *   5. negative paths (wrong reader, wrong key, missing PDF, forged cookie)
 *
 * A dedicated app instance is spawned on port 7791 with a generated admin
 * signer DID so admin paths are testable; the chain node must be running
 * (default http://127.0.0.1:8091).
 *
 * Usage: node scripts/smoke.mjs [appUrl]
 */

import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign as cryptoSign, randomBytes, randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";

const APP_URL = process.argv[2] ?? "http://127.0.0.1:7791";
const NODE_URL = process.env.CERT_NODE_URL ?? "http://127.0.0.1:8091";
const X25519_SPKI_PREFIX = Buffer.from("302a300506032b656e032100", "hex");
const X25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b656e04220420", "hex");
const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
const ED25519_PKCS8_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");

const READER_ID = `smoke-reader-${Date.now()}`;
let passed = 0;
let failed = 0;

function check(name, condition, detail) {
  if (condition) {
    passed += 1;
    console.log(`  ok  ${name}`);
  } else {
    failed += 1;
    console.error(`FAIL  ${name}${detail ? ` — ${detail}` : ""}`);
  }
}

function sha256Hex(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
}

function ephemeralReader() {
  const { publicKey, privateKey } = generateKeyPairSync("x25519");
  const publicHex = Buffer.from(publicKey.export({ type: "spki", format: "der" }))
    .subarray(X25519_SPKI_PREFIX.length)
    .toString("hex");
  const privateHex = Buffer.from(privateKey.export({ type: "pkcs8", format: "der" }))
    .subarray(X25519_PKCS8_PREFIX.length)
    .toString("hex");
  return { publicHex, privateHex };
}

function ephemeralSigner() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const publicHex = Buffer.from(publicKey.export({ type: "spki", format: "der" }))
    .subarray(ED25519_SPKI_PREFIX.length)
    .toString("hex");
  const privateHex = Buffer.from(privateKey.export({ type: "pkcs8", format: "der" }))
    .subarray(ED25519_PKCS8_PREFIX.length)
    .toString("hex");
  return { did: `did:key:ed25519:${publicHex}`, publicHex, privateHex };
}

function signUtf8(message, privateHex) {
  const privateKey = createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(privateHex, "hex")]),
    format: "der",
    type: "pkcs8",
  });
  return cryptoSign(null, Buffer.from(message, "utf8"), privateKey)
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

async function api(pathname, init) {
  const response = await fetch(`${APP_URL}${pathname}`, init);
  const text = await response.text();
  let body;
  try {
    body = JSON.parse(text);
  } catch {
    body = { raw: text };
  }
  return { status: response.status, body, cookies: response.headers.getSetCookie?.() ?? [] };
}

async function login(signer, readerDid) {
  const challenge = await api("/api/auth/challenge", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ did: signer.did }),
  });
  if (challenge.status !== 200) throw new Error(`challenge failed: ${JSON.stringify(challenge.body)}`);
  const signature = signUtf8(challenge.body.challenge, signer.privateHex);
  const verify = await api("/api/auth/verify", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ did: signer.did, signature, challenge: challenge.body.challenge, reader_did: readerDid }),
  });
  if (verify.status !== 200) throw new Error(`verify failed: ${JSON.stringify(verify.body)}`);
  const cookie = verify.cookies.find((c) => c.startsWith("cert_session="))?.split(";")[0];
  return { body: verify.body, cookie };
}

async function waitForApp(timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`${APP_URL}/api/health`);
      if (response.ok) return true;
    } catch {}
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  return false;
}

async function main() {
  console.log(`smoke target: ${APP_URL} (node ${NODE_URL})`);
  const adminWallet = ephemeralSigner();
  let child;
  if (!(await waitForApp(1000))) {
    console.log("app not running — spawning dedicated instance with generated admin did");
    const mainPath = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "src", "main.ts");
    child = spawn(process.execPath, [mainPath], {
      stdio: ["ignore", "pipe", "pipe"],
      env: {
        ...process.env,
        PORT: new URL(APP_URL).port,
        CERT_NODE_URL: NODE_URL,
        CERT_ADMIN_SIGNER_DID: adminWallet.did,
        CERT_RUNTIME_KEY_HEX: randomBytes(32).toString("hex"),
        CERT_AUTHOR_X25519_PRIVATE_KEY_HEX: randomBytes(32).toString("hex"),
      },
    });
    child.stdout.on("data", (chunk) => process.stdout.write(`[app] ${chunk}`));
    child.stderr.on("data", (chunk) => process.stderr.write(`[app] ${chunk}`));
    if (!(await waitForApp(15000))) {
      console.error("FAIL  app did not become healthy");
      if (child.pid) child.kill("SIGTERM");
      process.exit(1);
    }
  } else {
    console.log("app already running — admin-did override unavailable, admin sections rely on configured admin");
  }

  console.log("\n[1] health");
  const health = await api("/api/health");
  check("GET /api/health -> 200", health.status === 200, `status ${health.status}`);
  check("storage is chain-only", health.body?.storage === "chain-only (no database)");
  check("explorer url advertised", typeof health.body?.explorer_url === "string" && health.body.explorer_url.startsWith("http"));
  check("chain node healthy", health.body?.node_healthy === true, JSON.stringify(health.body));
  check("admin reader assigned", typeof health.body?.admin_reader_did === "string" && health.body.admin_reader_did.startsWith("did:key:x25519:"));

  console.log("\n[2] E2E submit + reader-private-key decrypt");
  const reader = ephemeralReader();
  const impostor = ephemeralReader();
  const pdfBytes = Buffer.concat([
    Buffer.from("%PDF-1.4\n% Citizen certificate smoke fixture\n"),
    Buffer.from("1 0 obj\n<< /Type /Catalog >>\nendobj\n"),
    Buffer.from(`% payload ${Date.now()}\n`.repeat(64)),
    Buffer.from("%%EOF\n"),
  ]);
  const expectedPdfSha = sha256Hex(pdfBytes);
  const fields = {
    recipient_name: "Maria Dela Cruz",
    certified_by: "Office of the Civic Registrar",
    certification_content:
      "Completed the Civic Records Integrity Training Program with distinction. This commitment is sealed end-to-end and anchored on the Citizen ledger.",
  };

  const submit = await api("/api/certificates", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      ...fields,
      pdf_base64: pdfBytes.toString("base64"),
      pdf_filename: "maria-certificate.pdf",
      readers: [{ reader_id: READER_ID, x25519_public_key: reader.publicHex }],
    }),
  });
  check("POST /api/certificates -> 201", submit.status === 201, JSON.stringify(submit.body).slice(0, 400));
  const entryId = submit.body?.entry_id;
  check("entry id returned", typeof entryId === "string" && entryId.length > 0);
  check("submit receipt carries block placement", typeof submit.body?.block_height === "number" && submit.body.block_height >= 0, JSON.stringify({ block_height: submit.body?.block_height, block_hash: submit.body?.block_hash }));
  check(
    `envelope within 16KB namespace cap (${submit.body?.envelope_bytes} bytes)`,
    typeof submit.body?.envelope_bytes === "number" && submit.body.envelope_bytes <= 16384
  );

  const publicList = await api("/api/certificates");
  const listedEntry = (publicList.body?.certificates ?? []).find((c) => c.entry_id === entryId);
  check("listing maps entry to its block", listedEntry && typeof listedEntry.block_height === "number", JSON.stringify(listedEntry));
  check("listing exposes explorer url", typeof publicList.body?.explorer_url === "string" && publicList.body.explorer_url.startsWith("http"));

  const decrypt = await api(`/api/certificates/${encodeURIComponent(entryId)}/decrypt`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ reader_id: READER_ID, reader_x25519_private_key_hex: reader.privateHex }),
  });
  check("reader-key decrypt -> 200", decrypt.status === 200, JSON.stringify(decrypt.body).slice(0, 300));
  const roundTrip = decrypt.body?.fields ?? {};
  check("fields round-trip (E2E path)", roundTrip.recipient_name === fields.recipient_name && roundTrip.certified_by === fields.certified_by);
  if (decrypt.body?.pdf) {
    const bytes = Buffer.from(decrypt.body.pdf.pdf_base64, "base64");
    check("pdf byte-identical (E2E path)", sha256Hex(bytes) === expectedPdfSha);
  } else {
    check("pdf byte-identical (E2E path)", false, "no pdf in response");
  }

  console.log("\n[3] wallet auth + admin/user flows");
  const noSession = await api("/api/my/certificates");
  check("querying without session -> 401", noSession.status === 401, `status ${noSession.status}`);

  const userSigner = ephemeralSigner();
  const userReader = ephemeralReader();
  const userReaderDid = `did:key:x25519:${userReader.publicHex}`;
  const userLogin = await login(userSigner, userReaderDid);
  check("user wallet login -> session", userLogin.body?.admin === false && Boolean(userLogin.cookie));
  const userCookie = userLogin.cookie;

  const userAdminAttempt = await api("/api/admin/certificates", { headers: { cookie: userCookie } });
  check("non-admin wallet blocked from admin API (403)", userAdminAttempt.status === 403, `status ${userAdminAttempt.status}`);

  const badChallenge = await api("/api/auth/verify", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ did: userSigner.did, signature: signUtf8("citizen-certificates-login:not:a:real-challenge", userSigner.privateHex), challenge: "citizen-certificates-login:not:a:real-challenge" }),
  });
  check("unissued challenge rejected (401)", badChallenge.status === 401, `status ${badChallenge.status}`);

  const adminLogin = await login(adminWallet, null);
  check("admin wallet login -> admin session", adminLogin.body?.admin === true, JSON.stringify(adminLogin.body));
  const adminCookie = adminLogin.cookie;

  const adminIssue = await api("/api/admin/certificates", {
    method: "POST",
    headers: { "content-type": "application/json", cookie: adminCookie },
    body: JSON.stringify({
      recipient_name: "Juan Santiago",
      certified_by: "Bureau of Civic Credentials",
      certification_content: "Awarded the Public Records Custodian certification after passing the ledger-integrity examination.",
      recipient_reader_did: userReaderDid,
      pdf_base64: pdfBytes.toString("base64"),
      pdf_filename: "juan-certificate.pdf",
    }),
  });
  check("admin issue -> 201", adminIssue.status === 201, JSON.stringify(adminIssue.body).slice(0, 400));
  check("admin issue carries block placement", typeof adminIssue.body?.block_height === "number", JSON.stringify({ block_height: adminIssue.body?.block_height }));
  const issuedId = adminIssue.body?.entry_id;
  check(
    "issued cert carries admin + recipient readers",
    Array.isArray(adminIssue.body?.authorized_readers) &&
      adminIssue.body.authorized_readers.includes(userReaderDid) &&
      adminIssue.body.authorized_readers.some((r) => r.startsWith("did:key:x25519:0db0fbd8"))
  );

  const userMy = await api("/api/my/certificates", { headers: { cookie: userCookie } });
  check("user list -> 200", userMy.status === 200);
  const myIds = (userMy.body?.certificates ?? []).map((c) => c.entry_id);
  check("user sees admin-issued cert", myIds.includes(issuedId), JSON.stringify(myIds));
  check("user does NOT see unrelated cert", !myIds.includes(entryId));

  const userDecrypt = await api(`/api/my/certificates/${encodeURIComponent(issuedId)}/decrypt`, {
    method: "POST",
    headers: { cookie: userCookie },
  });
  check("user decrypt -> 200", userDecrypt.status === 200, JSON.stringify(userDecrypt.body).slice(0, 300));
  check("user decrypt fields correct", userDecrypt.body?.fields?.recipient_name === "Juan Santiago");
  if (userDecrypt.body?.pdf) {
    const bytes = Buffer.from(userDecrypt.body.pdf.pdf_base64, "base64");
    check("user decrypt pdf byte-identical", sha256Hex(bytes) === expectedPdfSha);
  } else {
    check("user decrypt pdf byte-identical", false, "no pdf");
  }

  const userForeign = await api(`/api/my/certificates/${encodeURIComponent(entryId)}/decrypt`, {
    method: "POST",
    headers: { cookie: userCookie },
  });
  check("user cannot decrypt cert not addressed to them (403)", userForeign.status === 403, `status ${userForeign.status}`);

  const adminDecrypt = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/decrypt`, {
    method: "POST",
    headers: { cookie: adminCookie },
  });
  check("admin decrypt (author-path, admin reader) -> 200", adminDecrypt.status === 200, JSON.stringify(adminDecrypt.body).slice(0, 300));
  check("admin decrypt fields correct", adminDecrypt.body?.fields?.certified_by === "Bureau of Civic Credentials");

  const forged = await api("/api/my/certificates", { headers: { cookie: "cert_session=Zm9yZ2Vk.AAAA" } });
  check("forged session cookie rejected (401)", forged.status === 401, `status ${forged.status}`);

  console.log("\n[4] admin grants an additional decryptor (re-seal amendment)");
  const secondSigner = ephemeralSigner();
  const secondReader = ephemeralReader();
  const secondReaderDid = `did:key:x25519:${secondReader.publicHex}`;
  const secondLogin = await login(secondSigner, secondReaderDid);
  const secondCookie = secondLogin.cookie;

  const beforeGrant = await api("/api/my/certificates", { headers: { cookie: secondCookie } });
  const beforeIds = (beforeGrant.body?.certificates ?? []).map((c) => c.entry_id);
  check("second wallet cannot see the cert before the grant", !beforeIds.includes(issuedId), JSON.stringify(beforeIds));

  const grantAsUser = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/readers`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: secondCookie },
    body: JSON.stringify({ reader_did: secondReaderDid }),
  });
  check("non-admin cannot grant decryptors (403)", grantAsUser.status === 403, `status ${grantAsUser.status}`);

  const badGrant = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/readers`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: adminCookie },
    body: JSON.stringify({ reader_did: "not-a-did" }),
  });
  check("invalid reader did rejected (400)", badGrant.status === 400, `status ${badGrant.status}`);

  const grant = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/readers`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: adminCookie },
    body: JSON.stringify({ reader_did: secondReaderDid }),
  });
  check("admin grant -> 201", grant.status === 201, JSON.stringify(grant.body).slice(0, 400));
  const amendedId = grant.body?.entry_id;
  check(
    "grant re-issues as an amendment of the original",
    typeof amendedId === "string" && amendedId !== issuedId && grant.body?.amends_entry_id === issuedId
  );
  check(
    "amendment carries admin + recipient + new decryptor",
    Array.isArray(grant.body?.authorized_readers) &&
      grant.body.authorized_readers.includes(userReaderDid) &&
      grant.body.authorized_readers.includes(secondReaderDid) &&
      grant.body.authorized_readers.some((r) => r.startsWith("did:key:x25519:0db0fbd8"))
  );
  check("amendment carries block placement", typeof grant.body?.block_height === "number", JSON.stringify({ block_height: grant.body?.block_height }));

  const duplicateGrant = await api(`/api/admin/certificates/${encodeURIComponent(amendedId)}/readers`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: adminCookie },
    body: JSON.stringify({ reader_did: secondReaderDid }),
  });
  check("duplicate grant rejected (409)", duplicateGrant.status === 409, `status ${duplicateGrant.status}`);

  const supersededGrant = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/readers`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: adminCookie },
    body: JSON.stringify({ reader_did: `did:key:x25519:${ephemeralReader().publicHex}` }),
  });
  check("grant against superseded entry rejected (409)", supersededGrant.status === 409, `status ${supersededGrant.status}`);

  const afterGrant = await api("/api/my/certificates", { headers: { cookie: secondCookie } });
  const secondIds = (afterGrant.body?.certificates ?? []).map((c) => c.entry_id);
  check("second wallet sees the amended cert", secondIds.includes(amendedId), JSON.stringify(secondIds));
  check("superseded original hidden from listings", !secondIds.includes(issuedId));

  const user1After = await api("/api/my/certificates", { headers: { cookie: userCookie } });
  const user1Ids = (user1After.body?.certificates ?? []).map((c) => c.entry_id);
  check("original recipient still sees the amended cert", user1Ids.includes(amendedId) && !user1Ids.includes(issuedId), JSON.stringify(user1Ids));

  const secondDecrypt = await api(`/api/my/certificates/${encodeURIComponent(amendedId)}/decrypt`, {
    method: "POST",
    headers: { cookie: secondCookie },
  });
  check("second wallet decrypt -> 200", secondDecrypt.status === 200, JSON.stringify(secondDecrypt.body).slice(0, 300));
  check("second wallet decrypt fields correct", secondDecrypt.body?.fields?.recipient_name === "Juan Santiago");
  if (secondDecrypt.body?.pdf) {
    const bytes = Buffer.from(secondDecrypt.body.pdf.pdf_base64, "base64");
    check("second wallet pdf byte-identical", sha256Hex(bytes) === expectedPdfSha);
  } else {
    check("second wallet pdf byte-identical", false, "no pdf");
  }

  const oldEntryUser = await api(`/api/my/certificates/${encodeURIComponent(issuedId)}/decrypt`, {
    method: "POST",
    headers: { cookie: userCookie },
  });
  check("superseded entry no longer user-decryptable (403)", oldEntryUser.status === 403, `status ${oldEntryUser.status}`);

  const adminDecryptOld = await api(`/api/admin/certificates/${encodeURIComponent(issuedId)}/decrypt`, {
    method: "POST",
    headers: { cookie: adminCookie },
  });
  check("admin can still decrypt superseded original (history)", adminDecryptOld.status === 200, `status ${adminDecryptOld.status}`);

  console.log("\n[5] negative paths");
  const unknownReader = await api(`/api/certificates/${encodeURIComponent(entryId)}/decrypt`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ reader_id: "not-a-reader", reader_x25519_private_key_hex: reader.privateHex }),
  });
  check("unknown reader id rejected (403)", unknownReader.status === 403, `status ${unknownReader.status}`);

  const wrongKey = await api(`/api/certificates/${encodeURIComponent(entryId)}/decrypt`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ reader_id: READER_ID, reader_x25519_private_key_hex: impostor.privateHex }),
  });
  check("wrong reader private key rejected (403)", wrongKey.status === 403, `status ${wrongKey.status}`);

  const missingPdf = await api("/api/certificates", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ...fields, readers: [{ reader_id: READER_ID, x25519_public_key: reader.publicHex }] }),
  });
  check("submission without pdf rejected (400)", missingPdf.status === 400, `status ${missingPdf.status}`);

  console.log(`\nresult: ${passed} passed, ${failed} failed`);
  if (child?.pid) child.kill("SIGTERM");
  process.exit(failed === 0 ? 0 : 1);
}

main().catch((error) => {
  console.error("smoke crashed:", error);
  process.exit(1);
});
