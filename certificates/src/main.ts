/**
 * Standalone encrypted-certificate app server (node:http, zero dependencies).
 *
 *   GET  /                                  public user webapp (wallet login)
 *   GET  /admin                             admin console (admin wallet only)
 *   GET  /api/health                        node + config summary
 *   POST /api/auth/challenge                issue wallet login challenge
 *   POST /api/auth/verify                   verify ed25519 signature, mint session
 *   POST /api/auth/logout                   clear session
 *   GET  /api/auth/session                  current session info
 *   POST /api/certificates                  submit (legacy/E2E path, multipart or JSON)
 *   GET  /api/certificates                  public commitments listing
 *   POST /api/certificates/:id/decrypt      reader-private-key decrypt (E2E demo)
 *   GET  /api/my/certificates               session user's certificates
 *   POST /api/my/certificates/:id/decrypt   session user decrypt (fields+pdf)
 *   POST /api/my/certificates/:id/pdf       session user PDF download
 *   POST /api/admin/certificates            admin: issue a certificate
 *   GET  /api/admin/certificates            admin: list all certificates
 *   POST /api/admin/certificates/:id/decrypt   admin: decrypt any certificate
 *   POST /api/admin/certificates/:id/pdf       admin: PDF download
 *   POST /api/admin/certificates/:id/readers   admin: grant an additional decryptor
 */

import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { loadConfig } from "./config.ts";
import { CertChainClient } from "./chain.ts";
import { CertificateError, CertificateService } from "./service.ts";
import { AuthService, clearSessionCookie, sessionCookie, sessionFromCookie, type SessionPayload } from "./auth.ts";
import { USER_HTML } from "./pages/user.ts";
import { ADMIN_HTML } from "./pages/admin.ts";

const config = loadConfig();
const chain = new CertChainClient(config.nodeUrl, config.apiKey);
const service = new CertificateService(config, chain);
const sessionSecretHex = createHash("sha256")
  .update(`cert-session:${config.runtimeKeyHex}`)
  .digest("hex");
const auth = new AuthService({
  adminSignerDid: config.adminSignerDid,
  sessionSecretHex,
  sessionTtlSecs: config.sessionTtlSecs,
});

const MAX_BODY_BYTES = config.maxPdfBytes * 2 + 4 * 1024 * 1024;

function json(response: ServerResponse, status: number, body: unknown, extraHeaders: Record<string, string> = {}): void {
  const payload = JSON.stringify(body);
  response.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    ...extraHeaders,
  });
  response.end(payload);
}

async function readBody(request: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const chunk of request) {
    const buffer = chunk as Buffer;
    total += buffer.length;
    if (total > MAX_BODY_BYTES) {
      throw new CertificateError(413, `request body exceeds the ${MAX_BODY_BYTES} byte limit`);
    }
    chunks.push(buffer);
  }
  return Buffer.concat(chunks);
}

interface ParsedSubmission {
  recipient_name?: string;
  certified_by?: string;
  certification_content?: string;
  reader_id?: string;
  reader_x25519_public_key?: string;
  recipient_reader_did?: string;
  pdf?: { filename: string; mime_type: string; bytes: Buffer };
}

async function parseSubmission(request: IncomingMessage): Promise<ParsedSubmission> {
  const body = await readBody(request);
  const contentType = request.headers["content-type"] ?? "";
  if (contentType.includes("multipart/form-data")) {
    const undiciRequest = new Request("http://local/submit", {
      method: "POST",
      headers: { "content-type": contentType },
      body: new Uint8Array(body),
    });
    const formData = await undiciRequest.formData();
    const parsed: ParsedSubmission = {};
    for (const key of [
      "recipient_name",
      "certified_by",
      "certification_content",
      "reader_id",
      "reader_x25519_public_key",
      "recipient_reader_did",
    ] as const) {
      const value = formData.get(key);
      if (typeof value === "string" && value.trim()) parsed[key] = value.trim();
    }
    const file = formData.get("pdf");
    if (file && typeof file !== "string") {
      parsed.pdf = {
        filename: file.name || "certificate.pdf",
        mime_type: file.type || "application/pdf",
        bytes: Buffer.from(await file.arrayBuffer()),
      };
    }
    return parsed;
  }
  const parsedBody = JSON.parse(body.toString("utf8") || "{}") as Record<string, unknown>;
  const parsed: ParsedSubmission = {
    recipient_name: typeof parsedBody.recipient_name === "string" ? parsedBody.recipient_name : undefined,
    certified_by: typeof parsedBody.certified_by === "string" ? parsedBody.certified_by : undefined,
    certification_content:
      typeof parsedBody.certification_content === "string" ? parsedBody.certification_content : undefined,
    recipient_reader_did:
      typeof parsedBody.recipient_reader_did === "string" ? parsedBody.recipient_reader_did : undefined,
  };
  const readers = parsedBody.readers;
  if (Array.isArray(readers) && readers.length > 0) {
    const first = readers[0] as { reader_id?: string; x25519_public_key?: string };
    parsed.reader_id = first?.reader_id;
    parsed.reader_x25519_public_key = first?.x25519_public_key;
  }
  if (typeof parsedBody.pdf_base64 === "string" && parsedBody.pdf_base64) {
    parsed.pdf = {
      filename: typeof parsedBody.pdf_filename === "string" ? parsedBody.pdf_filename : "certificate.pdf",
      mime_type: "application/pdf",
      bytes: Buffer.from(parsedBody.pdf_base64, "base64"),
    };
  }
  return parsed;
}

function submissionReaders(parsed: ParsedSubmission): Array<{ reader_id: string; x25519_public_key: string }> | undefined {
  const readers: Array<{ reader_id: string; x25519_public_key: string }> = [];
  if (parsed.reader_id && parsed.reader_x25519_public_key) {
    readers.push({ reader_id: parsed.reader_id, x25519_public_key: parsed.reader_x25519_public_key });
  }
  const recipientDid = parsed.recipient_reader_did?.trim().toLowerCase() ?? "";
  if (recipientDid.startsWith("did:key:x25519:")) {
    readers.push({
      reader_id: recipientDid,
      x25519_public_key: recipientDid.slice("did:key:x25519:".length),
    });
  }
  return readers.length > 0 ? readers : undefined;
}

function requireSession(request: IncomingMessage): SessionPayload {
  const session = sessionFromCookie(request.headers.cookie, auth);
  if (!session) {
    throw new CertificateError(401, "wallet login required");
  }
  return session;
}

function requireAdmin(request: IncomingMessage): SessionPayload {
  const session = requireSession(request);
  if (!session.admin) {
    throw new CertificateError(403, "admin wallet required for this operation");
  }
  return session;
}

async function handle(request: IncomingMessage, response: ServerResponse): Promise<void> {
  const url = new URL(request.url ?? "/", `http://127.0.0.1:${config.port}`);
  const route = `${request.method} ${url.pathname}`;

  try {
    if (route === "GET /") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(USER_HTML);
      return;
    }
    if (route === "GET /admin") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(ADMIN_HTML);
      return;
    }

    if (route === "GET /api/health") {
      const nodeUp = await chain.health();
      json(response, 200, {
        app: "citizen-certificates",
        storage: "chain-only (no database)",
        node_url: config.nodeUrl,
        node_healthy: nodeUp,
        namespace: config.namespace,
        action: config.action,
        files_namespace: config.filesNamespace,
        admin_signer_did: config.adminSignerDid,
        admin_reader_did: config.adminReaderDid,
        explorer_url: config.explorerUrl,
        configured_readers: Object.keys(config.readers),
      });
      return;
    }

    if (route === "POST /api/auth/challenge") {
      const body = JSON.parse((await readBody(request)).toString("utf8") || "{}") as { did?: string };
      try {
        json(response, 200, auth.issueChallenge(body.did ?? ""));
      } catch (error) {
        throw new CertificateError(400, error instanceof Error ? error.message : "invalid challenge request");
      }
      return;
    }

    if (route === "POST /api/auth/verify") {
      const body = JSON.parse((await readBody(request)).toString("utf8") || "{}") as {
        did?: string;
        signature?: string;
        challenge?: string;
        reader_did?: string;
      };
      try {
        const session = auth.verify({
          did: body.did ?? "",
          signature: body.signature ?? "",
          challenge: body.challenge ?? "",
          readerDid: body.reader_did,
        });
        json(response, 200, {
          did: session.did,
          admin: session.admin,
          reader_did: session.reader_did,
          expires_at: session.expires_at,
        }, { "set-cookie": sessionCookie(auth.mintToken(session), config.sessionTtlSecs) });
      } catch (error) {
        throw new CertificateError(401, error instanceof Error ? error.message : "verification failed");
      }
      return;
    }

    if (route === "POST /api/auth/logout") {
      json(response, 200, { ok: true }, { "set-cookie": clearSessionCookie() });
      return;
    }

    if (route === "GET /api/auth/session") {
      const session = sessionFromCookie(request.headers.cookie, auth);
      if (!session) {
        json(response, 200, { authenticated: false });
        return;
      }
      json(response, 200, {
        authenticated: true,
        did: session.did,
        admin: session.admin,
        reader_did: session.reader_did,
        reader_public_key_hex: session.reader_public_key_hex,
      });
      return;
    }

    if (route === "GET /api/certificates") {
      json(response, 200, { certificates: await service.list(), explorer_url: config.explorerUrl });
      return;
    }

    if (route === "POST /api/certificates") {
      const parsed = await parseSubmission(request);
      const summary = await service.submit({
        recipient_name: parsed.recipient_name ?? "",
        certified_by: parsed.certified_by ?? "",
        certification_content: parsed.certification_content ?? "",
        pdf: parsed.pdf,
        readers: submissionReaders(parsed),
      });
      json(response, 201, summary);
      return;
    }

    const legacyDecryptMatch = /^\/api\/certificates\/([^/]+)\/(decrypt|pdf)$/.exec(url.pathname);
    if (legacyDecryptMatch && request.method === "POST") {
      const body = JSON.parse((await readBody(request)).toString("utf8") || "{}") as Record<string, unknown>;
      const readerId = typeof body.reader_id === "string" ? body.reader_id.trim() : "";
      const readerKey = typeof body.reader_x25519_private_key_hex === "string" ? body.reader_x25519_private_key_hex.trim() : "";
      if (!readerId || !readerKey) {
        throw new CertificateError(400, "reader_id and reader_x25519_private_key_hex are required");
      }
      const result = await service.decrypt({
        entryId: decodeURIComponent(legacyDecryptMatch[1]),
        readerId,
        readerPrivateKeyHex: readerKey,
        includePdf: true,
      });
      if (legacyDecryptMatch[2] === "pdf" && result.pdf) {
        response.writeHead(200, {
          "content-type": result.pdf.mime_type || "application/pdf",
          "content-disposition": `attachment; filename="${result.pdf.filename.replace(/"/g, "")}"`,
          "cache-control": "no-store",
        });
        response.end(result.pdf.bytes);
        return;
      }
      json(response, 200, {
        entry_id: result.entry_id,
        fields: result.fields,
        pdf: result.pdf
          ? {
              filename: result.pdf.filename,
              mime_type: result.pdf.mime_type,
              sha256: result.pdf.sha256,
              size_bytes: result.pdf.size_bytes,
              pdf_base64: result.pdf.bytes.toString("base64"),
            }
          : undefined,
      });
      return;
    }

    if (route === "GET /api/my/certificates") {
      const session = requireSession(request);
      if (!session.reader_did) {
        throw new CertificateError(
          400,
          "wallet did not share an x25519 reader key; reconnect the wallet with encryption access"
        );
      }
      json(response, 200, {
        certificates: await service.listFor([session.reader_did, session.did]),
        explorer_url: config.explorerUrl,
      });
      return;
    }

    const myMatch = /^\/api\/my\/certificates\/([^/]+)\/(decrypt|pdf)$/.exec(url.pathname);
    if (myMatch && request.method === "POST") {
      const session = requireSession(request);
      if (!session.reader_did) {
        throw new CertificateError(400, "wallet did not share an x25519 reader key");
      }
      const entryId = decodeURIComponent(myMatch[1]);
      const mine = await service.listFor([session.reader_did, session.did]);
      if (!mine.some((item) => item.entry_id === entryId)) {
        throw new CertificateError(403, "this certificate is not addressed to your wallet");
      }
      const result = await service.decryptViaAuthor({ entryId, readerId: session.reader_did });
      if (myMatch[2] === "pdf" && result.pdf) {
        response.writeHead(200, {
          "content-type": result.pdf.mime_type || "application/pdf",
          "content-disposition": `attachment; filename="${result.pdf.filename.replace(/"/g, "")}"`,
          "cache-control": "no-store",
        });
        response.end(result.pdf.bytes);
        return;
      }
      json(response, 200, {
        entry_id: result.entry_id,
        fields: result.fields,
        pdf: result.pdf
          ? {
              filename: result.pdf.filename,
              mime_type: result.pdf.mime_type,
              sha256: result.pdf.sha256,
              size_bytes: result.pdf.size_bytes,
              pdf_base64: result.pdf.bytes.toString("base64"),
            }
          : undefined,
      });
      return;
    }

    if (route === "POST /api/admin/certificates") {
      requireAdmin(request);
      const parsed = await parseSubmission(request);
      const summary = await service.submit({
        recipient_name: parsed.recipient_name ?? "",
        certified_by: parsed.certified_by ?? "",
        certification_content: parsed.certification_content ?? "",
        pdf: parsed.pdf,
        readers: submissionReaders(parsed),
      });
      json(response, 201, summary);
      return;
    }

    if (route === "GET /api/admin/certificates") {
      requireAdmin(request);
      json(response, 200, { certificates: await service.list(), explorer_url: config.explorerUrl });
      return;
    }

    const adminGrantMatch = /^\/api\/admin\/certificates\/([^/]+)\/readers$/.exec(url.pathname);
    if (adminGrantMatch && request.method === "POST") {
      requireAdmin(request);
      const body = JSON.parse((await readBody(request)).toString("utf8") || "{}") as { reader_did?: string };
      if (typeof body.reader_did !== "string" || !body.reader_did.trim()) {
        throw new CertificateError(400, "reader_did is required (did:key:x25519:…)");
      }
      const summary = await service.addReader({
        entryId: decodeURIComponent(adminGrantMatch[1]),
        readerDid: body.reader_did,
      });
      json(response, 201, summary);
      return;
    }

    const adminMatch = /^\/api\/admin\/certificates\/([^/]+)\/(decrypt|pdf)$/.exec(url.pathname);
    if (adminMatch && request.method === "POST") {
      requireAdmin(request);
      const result = await service.decryptViaAuthor({
        entryId: decodeURIComponent(adminMatch[1]),
        readerId: config.adminReaderDid,
      });
      if (adminMatch[2] === "pdf" && result.pdf) {
        response.writeHead(200, {
          "content-type": result.pdf.mime_type || "application/pdf",
          "content-disposition": `attachment; filename="${result.pdf.filename.replace(/"/g, "")}"`,
          "cache-control": "no-store",
        });
        response.end(result.pdf.bytes);
        return;
      }
      json(response, 200, {
        entry_id: result.entry_id,
        fields: result.fields,
        pdf: result.pdf
          ? {
              filename: result.pdf.filename,
              mime_type: result.pdf.mime_type,
              sha256: result.pdf.sha256,
              size_bytes: result.pdf.size_bytes,
              pdf_base64: result.pdf.bytes.toString("base64"),
            }
          : undefined,
      });
      return;
    }

    json(response, 404, { error: `no route for ${route}` });
  } catch (error) {
    if (error instanceof CertificateError) {
      json(response, error.status, { error: error.message });
      return;
    }
    const message = error instanceof Error ? error.message : String(error);
    json(response, 502, { error: message });
  }
}

const server = createServer((request, response) => {
  void handle(request, response);
});

server.listen(config.port, "127.0.0.1", () => {
  console.log(
    `[citizen-certificates] listening on http://127.0.0.1:${config.port} ` +
      `(user app / · admin console /admin · node ${config.nodeUrl} · namespace ${config.namespace} · ` +
      `files ${config.filesNamespace} · storage: chain-only)`
  );
});

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, () => {
    server.close(() => process.exit(0));
  });
}
