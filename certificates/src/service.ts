/**
 * Certificate submission service — chain-only, no database.
 *
 * Submit:  seal PDF (AES-256-GCM) -> consent receipt -> file intent ->
 *          ciphertext upload -> manifest-bound commit (certificates.files);
 *          then seal the form fields (chacha20-poly1305 under a fresh DEK,
 *          DEK wrapped per authorized reader via X25519 ECDH) and submit the
 *          runtime envelope into forms.commitment — byte-compatible with the
 *          landing-page onboarding relay.
 *
 * Read:    list forms.commitment entries; an authorized reader unwraps the
 *          DEK with their X25519 private key, opens the fields, then
 *          consent-gated file read + download + AES-GCM open for the PDF.
 */

import { randomUUID } from "node:crypto";
import type { CertConfig } from "./config.ts";
import { CertChainClient } from "./chain.ts";
import {
  canonicalJson,
  certificateObjectId,
  didFromPublicKeyHex,
  publicKeyFromPrivateKeyHex,
  buildFileCommitEnvelope,
  buildSignedEntry,
  buildRuntimeEnvelope,
} from "./envelope.ts";
import {
  exportX25519PublicKeyHex,
  normalizeX25519PublicKeyHex,
  openFields,
  openPdf,
  resolveAuthorX25519KeyPair,
  sealFields,
  sealPdf,
  sha256Hex,
  unwrapDekForReader,
  unwrapDekAsAuthor,
  wrapDekForReader,
  x25519PrivateKeyFromHex,
} from "./crypto.ts";

export const WRAP_ALGORITHM = "x25519-chacha20poly1305";

export interface CertificateInput {
  recipient_name: string;
  certified_by: string;
  certification_content: string;
  pdf?: { filename: string; mime_type: string; bytes: Buffer };
  readers?: Array<{ reader_id: string; x25519_public_key: string }>;
}

export interface SubmitSummary {
  entry_id: string;
  object_id: string;
  data_hash: string;
  receipt_id?: string;
  block_height?: number;
  block_hash?: string;
  entry_hash?: string;
  manifest_id: string;
  intent_id: string;
  authorized_readers: string[];
  envelope_bytes: number;
  amends_entry_id?: string;
}

export interface CertificateListItem {
  entry_id: string;
  object_id: string;
  data_hash: string;
  timestamp: number;
  authorized_readers: string[];
  attachment_present: boolean;
  author: string;
  block_height: number | null;
  amends_entry_id?: string;
}

export class CertificateError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

interface CertificateEntry {
  entry_id: string;
  namespace: string;
  action: string;
  object_id: string;
  author: string;
  timestamp: number;
  privacy_flag?: boolean;
  privacy_mode?: string;
  ciphertext_hex?: string;
  nonce_hex?: string;
  authorized_readers?: string[];
  key_wrapped_secrets?: Array<{ reader_id: string; wrapped_dek: string; wrap_algorithm?: string }>;
  payload: {
    data_hash?: string;
    encrypted_form_url?: string;
    hybrid_author_x25519_public_key?: string;
    attachment_present?: boolean;
    amends_entry_id?: string;
    [key: string]: unknown;
  };
}

export class CertificateService {
  private readonly config: CertConfig;
  private readonly chain: CertChainClient;
  private readonly authorDid: string;
  private readonly authorPublicKeyHex: string;
  private readonly authorX25519PrivateKey: ReturnType<typeof x25519PrivateKeyFromHex>;

  constructor(config: CertConfig, chain: CertChainClient) {
    this.config = config;
    this.chain = chain;
    this.authorPublicKeyHex = publicKeyFromPrivateKeyHex(config.runtimeKeyHex);
    this.authorDid = didFromPublicKeyHex(this.authorPublicKeyHex);
    this.authorX25519PrivateKey = x25519PrivateKeyFromHex(config.authorX25519PrivateKeyHex);
  }

  async submit(input: CertificateInput): Promise<SubmitSummary> {
    const recipientName = input.recipient_name?.trim();
    const certifiedBy = input.certified_by?.trim();
    const content = input.certification_content?.trim();
    if (!recipientName) throw new CertificateError(400, "recipient_name is required");
    if (!certifiedBy) throw new CertificateError(400, "certified_by is required");
    if (!content) throw new CertificateError(400, "certification_content is required");
    if (!input.pdf || input.pdf.bytes.length === 0) {
      throw new CertificateError(400, "a PDF certificate attachment is required");
    }
    if (input.pdf.bytes.length > this.config.maxPdfBytes) {
      throw new CertificateError(
        413,
        `PDF exceeds the ${this.config.maxPdfBytes} byte limit (${input.pdf.bytes.length} bytes)`
      );
    }

    const readers = this.resolveReaders(input.readers ?? []);
    if (readers.size === 0) {
      throw new CertificateError(
        400,
        "at least one authorized reader is required (configure CERT_READER_X25519_PUBLIC_KEYS_JSON or submit a reader key with the form)"
      );
    }

    const entryId = randomUUID();
    const now = Math.floor(Date.now() / 1000);
    const expiresAt = now + this.config.consentTtlSecs;
    const authorKeyPair = resolveAuthorX25519KeyPair(this.config.authorX25519PrivateKeyHex);

    const sealedPdf = sealPdf(input.pdf.bytes);
    const ciphertextHash = `sha256:${sha256Hex(sealedPdf.ciphertext)}`;
    const pdfPlaintextHash = `sha256:${sha256Hex(input.pdf.bytes)}`;

    const fileObjectId = `certificate_file:${sha256Hex(sealedPdf.ciphertext)}`;

    const consentEntry = buildSignedEntry(
      {
        namespace: "consent.receipt",
        action: "CONSENT_GRANTED",
        object_id: fileObjectId,
        payload: {
          data_hash: ciphertextHash,
          policy_ref: this.config.policyRef,
          purposes: ["certificate-delivery"],
          granted_at: now,
          expires_at: expiresAt,
        },
        author: this.authorDid,
        authorPublicKeyHex: this.authorPublicKeyHex,
      },
      this.config.runtimeKeyHex
    );
    await this.chain.submitEntry(consentEntry);

    const intent = await this.chain.createFileIntent({
      namespace: this.config.filesNamespace,
      object_id: fileObjectId,
      author_did: this.authorDid,
      mime_type: "application/octet-stream",
      file_size_bytes: sealedPdf.ciphertext.length,
      encryption_mode: "aes-gcm-256",
      consent_receipt: {
        subject_did: fileObjectId,
        data_hash: ciphertextHash,
        policy_ref: this.config.policyRef,
        granted_at: now,
        expires_at: expiresAt,
        authorized_readers: [],
      },
    });
    await this.chain.uploadCiphertext(intent.upload.upload_url, new Uint8Array(sealedPdf.ciphertext));

    const manifest = {
      namespace: this.config.filesNamespace,
      object_id: fileObjectId,
      author_did: this.authorDid,
      mime_type: "application/octet-stream",
      file_size_bytes: sealedPdf.ciphertext.length,
      encryption_mode: "aes-gcm-256",
      file_ref: intent.upload.object_ref,
      ciphertext_hash: ciphertextHash,
      payload_commitment: pdfPlaintextHash,
    };
    const manifestId = `sha256:${sha256Hex(canonicalJson(manifest))}`;

    const commitEnvelope = buildFileCommitEnvelope({
      namespace: this.config.filesNamespace,
      objectId: fileObjectId,
      payload: {
        manifest_id: manifestId,
        intent_id: intent.intent_id,
        object_id: fileObjectId,
        entry_id: entryId,
        file_kind: "certificate-pdf",
      },
      authorDid: this.authorDid,
      signingKeyHex: this.config.runtimeKeyHex,
    });
    await this.chain.commitFile(
      { intent_id: intent.intent_id, manifest, envelope: commitEnvelope },
      `certificate-${manifestId}`
    );

    const pdfKeyWraps = Array.from(readers.entries()).map(([readerId, publicKeyHex]) => ({
      reader_id: readerId,
      wrapped_key: wrapDekForReader({
        dek: sealedPdf.key,
        authorPrivateKey: authorKeyPair.privateKey,
        readerPublicKeyHex: publicKeyHex,
        wrapContext: `${entryId}:pdf:${readerId}`,
      }),
      wrap_algorithm: WRAP_ALGORITHM,
    }));

    const fields = {
      schema_version: "1.0.0",
      submitted_at: new Date().toISOString(),
      recipient_name: recipientName,
      certified_by: certifiedBy,
      certification_content: content,
      attachment: {
        filename: input.pdf.filename || "certificate.pdf",
        mime_type: input.pdf.mime_type || "application/pdf",
        size_bytes: input.pdf.bytes.length,
        plaintext_sha256: pdfPlaintextHash,
        encryption_mode: "aes-256-gcm",
        iv_hex: sealedPdf.iv.toString("hex"),
        ciphertext_hash: ciphertextHash,
        namespace: this.config.filesNamespace,
        object_id: fileObjectId,
        intent_id: intent.intent_id,
        manifest_id: manifestId,
        file_ref: intent.upload.object_ref,
        consent: {
          policy_ref: this.config.policyRef,
          granted_at: now,
          expires_at: expiresAt,
        },
        key_wrapped_secrets: pdfKeyWraps,
        reader_public_keys: Object.fromEntries(readers),
      },
    };

    const plaintextJson = canonicalJson(fields);
    const dataHash = `sha256:${sha256Hex(plaintextJson)}`;
    const objectId = certificateObjectId(dataHash);
    const sealedFields = sealFields(plaintextJson);

    const authorizedReaders = Array.from(readers.keys());
    const keyWrappedSecrets = authorizedReaders.map((readerId) => ({
      reader_id: readerId,
      wrapped_dek: wrapDekForReader({
        dek: sealedFields.dek,
        authorPrivateKey: authorKeyPair.privateKey,
        readerPublicKeyHex: readers.get(readerId)!,
        wrapContext: `${entryId}:${readerId}`,
      }),
      wrap_algorithm: WRAP_ALGORITHM,
    }));

    const envelope = buildRuntimeEnvelope({
      namespace: this.config.namespace,
      action: this.config.action,
      objectId,
      entryId,
      entryPayload: {
        data_hash: dataHash,
        encrypted_form_url: `certificates://${objectId}`,
        attachment_present: true,
        policy_ref: this.config.policyRef,
        hybrid_author_x25519_public_key: authorKeyPair.publicKeyHex,
      },
      privacy: {
        privacy_flag: true,
        privacy_mode: "hybrid",
        payload_commitment: dataHash,
        ciphertext_hex: sealedFields.ciphertext.toString("hex"),
        nonce_hex: sealedFields.nonce.toString("hex"),
        authorized_readers: authorizedReaders,
        key_wrapped_secrets: keyWrappedSecrets,
        consent_receipt: {
          subject_did: this.authorDid,
          data_hash: dataHash,
          policy_ref: this.config.policyRef,
          granted_at: now,
          expires_at: expiresAt,
          authorized_readers: authorizedReaders,
          field_reader_acls: {},
        },
      },
      author: this.config.author,
      authorPublicKeyHex: this.authorPublicKeyHex,
      signingKeyHex: this.config.runtimeKeyHex,
    });

    const envelopeBytes = Buffer.byteLength(JSON.stringify(envelope), "utf8");
    const namespaceCap = 16384;
    if (envelopeBytes > namespaceCap) {
      throw new CertificateError(
        413,
        `sealed entry is ${envelopeBytes} bytes and exceeds the ${namespaceCap} byte ${this.config.namespace} limit; shorten the certification content or reduce readers`
      );
    }

    const submitted = await this.chain.submitEnvelope(envelope);
    if (!submitted.receipt_id && !submitted.entry_id) {
      throw new CertificateError(502, "node accepted neither a receipt id nor an entry id");
    }

    return {
      entry_id: entryId,
      object_id: objectId,
      data_hash: dataHash,
      receipt_id: submitted.receipt_id,
      block_height: submitted.block_height,
      block_hash: submitted.block_hash,
      entry_hash: submitted.entry_hash,
      manifest_id: manifestId,
      intent_id: intent.intent_id,
      authorized_readers: authorizedReaders,
      envelope_bytes: envelopeBytes,
    };
  }

  async list(): Promise<CertificateListItem[]> {
    const entries = await this.chain.listEntries(this.config.namespace);
    const items = entries
      .filter((entry) => (entry.action as string) === this.config.action)
      .map((entry) => {
        const cert = entry as unknown as CertificateEntry;
        return {
          entry_id: cert.entry_id,
          object_id: cert.object_id,
          data_hash: cert.payload.data_hash ?? "",
          timestamp: cert.timestamp,
          authorized_readers: cert.authorized_readers ?? [],
          attachment_present: cert.payload.attachment_present === true,
          author: cert.author,
          block_height: null as number | null,
          amends_entry_id: cert.payload.amends_entry_id,
        };
      });
    // Reader-grant amendments re-issue a certificate as a new entry; listings
    // show the latest version only (the superseded entries stay on chain for
    // audit history and remain admin-decryptable by entry id).
    const superseded = new Set(
      items.map((item) => item.amends_entry_id).filter((value): value is string => typeof value === "string")
    );
    const live = items.filter((item) => !superseded.has(item.entry_id));
    return this.enrichWithBlockHeights(live);
  }

  /**
   * Chain-derived block placement (no DB): walk blocks newest→oldest and map
   * each certificate entry_id to the height of the block that stored it.
   */
  private async enrichWithBlockHeights(items: CertificateListItem[]): Promise<CertificateListItem[]> {
    if (items.length === 0) return items;
    const wanted = new Set(items.map((item) => item.entry_id));
    const placement = new Map<string, number>();
    const maxBlocks = 2000;
    try {
      let height = await this.chain.latestBlockHeight();
      for (let scanned = 0; scanned < maxBlocks && height >= 0 && wanted.size > placement.size; scanned += 1) {
        const entryIds = await this.chain.getBlockEntries(height);
        for (const entryId of entryIds) {
          if (wanted.has(entryId) && !placement.has(entryId)) placement.set(entryId, height);
        }
        if (height === 0) break;
        height -= 1;
      }
    } catch {
      // block scan is best-effort enrichment; listing still works without it
    }
    for (const item of items) {
      const found = placement.get(item.entry_id);
      if (found !== undefined) item.block_height = found;
    }
    return items;
  }

  async decrypt(params: {
    entryId: string;
    readerId: string;
    readerPrivateKeyHex: string | null;
    authorPublicKeyHexOverride?: string;
    includePdf: boolean;
  }): Promise<{
    entry_id: string;
    fields: Record<string, unknown>;
    pdf?: { filename: string; mime_type: string; sha256: string; size_bytes: number; bytes: Buffer };
  }> {
    const entry = await this.findEntry(params.entryId);
    if (entry.privacy_mode !== "hybrid" || !entry.ciphertext_hex || !entry.nonce_hex) {
      throw new CertificateError(422, "entry is not a hybrid-encrypted certificate submission");
    }
    const authorKeyHex = entry.payload.hybrid_author_x25519_public_key;
    if (!authorKeyHex) {
      throw new CertificateError(422, "entry is missing hybrid_author_x25519_public_key");
    }
    const wrapped = (entry.key_wrapped_secrets ?? []).find(
      (secret) => secret.reader_id.toLowerCase() === params.readerId.toLowerCase()
    );
    if (!wrapped) {
      throw new CertificateError(
        403,
        `reader "${params.readerId}" is not an authorized reader for this certificate`
      );
    }

    let dek: Buffer;
    if (params.readerPrivateKeyHex) {
      let readerPrivateKey;
      try {
        readerPrivateKey = x25519PrivateKeyFromHex(params.readerPrivateKeyHex);
      } catch {
        throw new CertificateError(400, "reader_x25519_private_key_hex must be 32-byte hex");
      }
      try {
        dek = unwrapDekForReader({
          wrappedHex: wrapped.wrapped_dek,
          readerPrivateKey,
          authorPublicKeyHex: authorKeyHex,
          wrapContext: `${entry.entry_id}:${params.readerId}`,
        });
      } catch {
        throw new CertificateError(403, "DEK unwrap failed: wrong reader private key or corrupted wrap");
      }
    } else if (params.authorPublicKeyHexOverride) {
      if (authorKeyHex !== this.authorX25519PublicKeyHex()) {
        throw new CertificateError(
          422,
          "entry was sealed by a different author key; this server cannot author-decrypt it"
        );
      }
      try {
        dek = unwrapDekAsAuthor({
          wrappedHex: wrapped.wrapped_dek,
          authorPrivateKey: this.authorX25519PrivateKey,
          readerPublicKeyHex: params.authorPublicKeyHexOverride,
        });
      } catch {
        throw new CertificateError(422, "author-path DEK unwrap failed: corrupted wrap");
      }
    } else {
      throw new CertificateError(400, "a reader private key or author-path reader id is required");
    }

    let fields: Record<string, unknown>;
    try {
      fields = JSON.parse(
        openFields(dek, Buffer.from(entry.nonce_hex, "hex"), Buffer.from(entry.ciphertext_hex, "hex"))
      ) as Record<string, unknown>;
    } catch {
      throw new CertificateError(422, "field decryption failed: ciphertext integrity check failed");
    }

    if (!params.includePdf) {
      return { entry_id: entry.entry_id, fields };
    }

    const attachment = fields.attachment as
      | {
          filename: string;
          mime_type: string;
          size_bytes: number;
          plaintext_sha256: string;
          iv_hex: string;
          ciphertext_hash: string;
          namespace: string;
          object_id: string;
          intent_id: string;
          manifest_id: string;
          consent: { policy_ref: string; granted_at: number; expires_at: number };
          key_wrapped_secrets: Array<{ reader_id: string; wrapped_key: string }>;
        }
      | undefined;
    if (!attachment) {
      throw new CertificateError(422, "certificate fields do not reference a PDF attachment");
    }

    await this.chain.readFile({
      manifest_id: attachment.manifest_id,
      reader_did: params.readerId,
      consent_receipt: {
        subject_did: attachment.object_id,
        data_hash: attachment.ciphertext_hash,
        policy_ref: attachment.consent.policy_ref,
        granted_at: attachment.consent.granted_at,
        expires_at: attachment.consent.expires_at,
        authorized_readers: [],
      },
    });

    const downloadPath = `/api/v1/files/local/${encodeURIComponent(attachment.namespace)}/${encodeURIComponent(
      attachment.object_id
    )}/${encodeURIComponent(attachment.intent_id)}`;
    const download = await this.chain.downloadCiphertext(downloadPath);
    const ciphertext = Buffer.from(download.ciphertext_b64, "base64");
    const observedHash = `sha256:${sha256Hex(ciphertext)}`;
    if (observedHash !== attachment.ciphertext_hash) {
      throw new CertificateError(422, "downloaded PDF ciphertext hash does not match the sealed manifest");
    }

    const pdfWrap = attachment.key_wrapped_secrets.find(
      (secret) => secret.reader_id.toLowerCase() === params.readerId.toLowerCase()
    );
    if (!pdfWrap) {
      throw new CertificateError(403, `reader "${params.readerId}" has no wrapped PDF key for this certificate`);
    }
    let pdfKey: Buffer;
    try {
      if (params.readerPrivateKeyHex) {
        pdfKey = unwrapDekForReader({
          wrappedHex: pdfWrap.wrapped_key,
          readerPrivateKey: x25519PrivateKeyFromHex(params.readerPrivateKeyHex),
          authorPublicKeyHex: authorKeyHex,
          wrapContext: `${entry.entry_id}:pdf:${params.readerId}`,
        });
      } else {
        pdfKey = unwrapDekAsAuthor({
          wrappedHex: pdfWrap.wrapped_key,
          authorPrivateKey: this.authorX25519PrivateKey,
          readerPublicKeyHex: params.authorPublicKeyHexOverride!,
        });
      }
    } catch {
      throw new CertificateError(403, "PDF key unwrap failed: wrong reader key");
    }

    let pdfBytes: Buffer;
    try {
      pdfBytes = openPdf(pdfKey, Buffer.from(attachment.iv_hex, "hex"), ciphertext);
    } catch {
      throw new CertificateError(422, "PDF decryption failed: ciphertext integrity check failed");
    }
    const pdfHash = `sha256:${sha256Hex(pdfBytes)}`;
    if (pdfHash !== attachment.plaintext_sha256) {
      throw new CertificateError(422, "decrypted PDF hash does not match the committed plaintext hash");
    }

    return {
      entry_id: entry.entry_id,
      fields,
      pdf: {
        filename: attachment.filename,
        mime_type: attachment.mime_type,
        sha256: pdfHash,
        size_bytes: pdfBytes.length,
        bytes: pdfBytes,
      },
    };
  }

  private async findEntry(entryId: string, entries?: unknown[]): Promise<CertificateEntry> {
    const all = entries ?? (await this.chain.listEntries(this.config.namespace));
    const match = all.find((entry) => (entry as { entry_id?: string }).entry_id === entryId);
    if (!match) {
      throw new CertificateError(404, `certificate entry ${entryId} not found in ${this.config.namespace}`);
    }
    return match as unknown as CertificateEntry;
  }

  authorX25519PublicKeyHex(): string {
    return exportX25519PublicKeyHex(this.authorX25519PrivateKey);
  }

  private resolveReaders(extra: Array<{ reader_id: string; x25519_public_key: string }>): Map<string, string> {
    const readers = new Map<string, string>();
    if (this.config.adminReaderDid && this.config.adminReaderPublicKeyHex) {
      readers.set(this.config.adminReaderDid, this.config.adminReaderPublicKeyHex);
    }
    for (const [readerId, publicKeyHex] of Object.entries(this.config.readers)) {
      readers.set(readerId, publicKeyHex);
    }
    for (const reader of extra) {
      const readerId = reader.reader_id?.trim().toLowerCase();
      const normalized = normalizeX25519PublicKeyHex(reader.x25519_public_key ?? "");
      if (!readerId || !normalized) continue;
      readers.set(readerId, normalized);
    }
    return readers;
  }

  async listFor(readerIds: string[]): Promise<CertificateListItem[]> {
    const wanted = new Set(readerIds.map((id) => id.toLowerCase()));
    const all = await this.list();
    return all.filter((item) =>
      item.authorized_readers.some((reader) => wanted.has(reader.toLowerCase()))
    );
  }

  /**
   * Author-path decrypt: the server is the sealing X25519 author, so it can
   * open any per-reader wrap it created (ECDH symmetry) once access control
   * has authorized the requester. Reader public key comes from the reader's
   * did:key:x25519 identity or the configured admin reader.
   */
  async decryptViaAuthor(params: {
    entryId: string;
    readerId: string;
  }): Promise<Awaited<ReturnType<CertificateService["decrypt"]>>> {
    const readerId = params.readerId.trim().toLowerCase();
    let readerPublicKeyHex: string | null = null;
    if (readerId === this.config.adminReaderDid.toLowerCase()) {
      readerPublicKeyHex = this.config.adminReaderPublicKeyHex;
    } else if (readerId.startsWith("did:key:x25519:")) {
      readerPublicKeyHex = normalizeX25519PublicKeyHex(readerId.slice("did:key:x25519:".length));
    }
    if (!readerPublicKeyHex) {
      throw new CertificateError(
        400,
        "author-path decrypt requires a did:key:x25519 reader id or the configured admin reader"
      );
    }
    return this.decrypt({
      entryId: params.entryId,
      readerId,
      readerPrivateKeyHex: null,
      authorPublicKeyHexOverride: readerPublicKeyHex,
      includePdf: true,
    });
  }

  /**
   * Admin grants an additional decryptor for a certificate this app sealed.
   * The chain is append-only, so the grant re-seals the SAME fields and the
   * SAME PDF (off-chain ciphertext is untouched) under the extended reader
   * set and submits an amendment entry that supersedes the original via
   * payload.amends_entry_id. Listings show the latest version; the superseded
   * entries stay on chain for audit and remain admin-decryptable by entry id.
   */
  async addReader(params: { entryId: string; readerDid: string }): Promise<SubmitSummary> {
    const readerDid = params.readerDid.trim().toLowerCase();
    const didPrefix = "did:key:x25519:";
    const newReaderKey = readerDid.startsWith(didPrefix)
      ? normalizeX25519PublicKeyHex(readerDid.slice(didPrefix.length))
      : null;
    if (!newReaderKey) {
      throw new CertificateError(400, "reader_did must be a did:key:x25519:<64-hex> wallet reader id");
    }

    const entries = await this.chain.listEntries(this.config.namespace);
    const entry = await this.findEntry(params.entryId, entries);
    if (entry.payload.hybrid_author_x25519_public_key !== this.authorX25519PublicKeyHex()) {
      throw new CertificateError(
        422,
        "certificate was sealed by a different author key; only certificates this app issued can be re-sealed"
      );
    }
    const superseder = entries.find((candidate) => {
      const cert = candidate as unknown as CertificateEntry;
      return cert.action === this.config.action && cert.payload?.amends_entry_id === entry.entry_id;
    }) as unknown as CertificateEntry | undefined;
    if (superseder) {
      throw new CertificateError(
        409,
        `certificate has already been amended by entry ${superseder.entry_id}; grant readers against the latest version`
      );
    }
    const existingReaders = (entry.authorized_readers ?? []).map((reader) => reader.toLowerCase());
    if (existingReaders.includes(readerDid)) {
      throw new CertificateError(409, "reader is already an authorized decryptor for this certificate");
    }

    const adminReaderId = this.config.adminReaderDid.toLowerCase();
    const opened = await this.decrypt({
      entryId: entry.entry_id,
      readerId: this.config.adminReaderDid,
      readerPrivateKeyHex: null,
      authorPublicKeyHexOverride: this.config.adminReaderPublicKeyHex,
      includePdf: false,
    });
    const fields = opened.fields as {
      attachment?: {
        key_wrapped_secrets: Array<{ reader_id: string; wrapped_key: string }>;
        reader_public_keys?: Record<string, string>;
      };
    };
    const attachment = fields.attachment;
    if (!attachment || !Array.isArray(attachment.key_wrapped_secrets)) {
      throw new CertificateError(422, "certificate fields do not carry a PDF attachment key table");
    }
    const adminPdfWrap = attachment.key_wrapped_secrets.find(
      (wrap) => wrap.reader_id.toLowerCase() === adminReaderId
    );
    if (!adminPdfWrap) {
      throw new CertificateError(422, "admin reader has no wrapped PDF key for this certificate");
    }
    let pdfKey: Buffer;
    try {
      pdfKey = unwrapDekAsAuthor({
        wrappedHex: adminPdfWrap.wrapped_key,
        authorPrivateKey: this.authorX25519PrivateKey,
        readerPublicKeyHex: this.config.adminReaderPublicKeyHex,
      });
    } catch {
      throw new CertificateError(422, "author-path PDF key unwrap failed: corrupted wrap");
    }

    const readerKeys = new Map<string, string>();
    for (const existing of entry.authorized_readers ?? []) {
      const key = this.readerPublicKeyFor(existing, attachment.reader_public_keys);
      if (!key) {
        throw new CertificateError(
          422,
          `cannot re-seal: no recoverable x25519 public key for reader "${existing}" (wallet readers use did:key:x25519 ids)`
        );
      }
      readerKeys.set(existing.toLowerCase(), key);
    }
    readerKeys.set(readerDid, newReaderKey);

    const newEntryId = randomUUID();
    const authorPrivateKey = this.authorX25519PrivateKey;
    const authorPublicKeyHex = this.authorX25519PublicKeyHex();

    attachment.key_wrapped_secrets = Array.from(readerKeys.entries()).map(([rid, publicKeyHex]) => ({
      reader_id: rid,
      wrapped_key: wrapDekForReader({
        dek: pdfKey,
        authorPrivateKey,
        readerPublicKeyHex: publicKeyHex,
        wrapContext: `${newEntryId}:pdf:${rid}`,
      }),
      wrap_algorithm: WRAP_ALGORITHM,
    }));
    attachment.reader_public_keys = Object.fromEntries(readerKeys);

    const plaintextJson = canonicalJson(fields);
    const dataHash = `sha256:${sha256Hex(plaintextJson)}`;
    const objectId = certificateObjectId(dataHash);
    const sealedFields = sealFields(plaintextJson);

    const authorizedReaders = Array.from(readerKeys.keys());
    const keyWrappedSecrets = authorizedReaders.map((rid) => ({
      reader_id: rid,
      wrapped_dek: wrapDekForReader({
        dek: sealedFields.dek,
        authorPrivateKey,
        readerPublicKeyHex: readerKeys.get(rid)!,
        wrapContext: `${newEntryId}:${rid}`,
      }),
      wrap_algorithm: WRAP_ALGORITHM,
    }));

    const now = Math.floor(Date.now() / 1000);
    const expiresAt = now + this.config.consentTtlSecs;
    const envelope = buildRuntimeEnvelope({
      namespace: this.config.namespace,
      action: this.config.action,
      objectId,
      entryId: newEntryId,
      entryPayload: {
        data_hash: dataHash,
        encrypted_form_url: `certificates://${objectId}`,
        attachment_present: true,
        policy_ref: this.config.policyRef,
        hybrid_author_x25519_public_key: authorPublicKeyHex,
        amends_entry_id: entry.entry_id,
      },
      privacy: {
        privacy_flag: true,
        privacy_mode: "hybrid",
        payload_commitment: dataHash,
        ciphertext_hex: sealedFields.ciphertext.toString("hex"),
        nonce_hex: sealedFields.nonce.toString("hex"),
        authorized_readers: authorizedReaders,
        key_wrapped_secrets: keyWrappedSecrets,
        consent_receipt: {
          subject_did: this.authorDid,
          data_hash: dataHash,
          policy_ref: this.config.policyRef,
          granted_at: now,
          expires_at: expiresAt,
          authorized_readers: authorizedReaders,
          field_reader_acls: {},
        },
      },
      author: this.config.author,
      authorPublicKeyHex: this.authorPublicKeyHex,
      signingKeyHex: this.config.runtimeKeyHex,
    });

    const envelopeBytes = Buffer.byteLength(JSON.stringify(envelope), "utf8");
    const namespaceCap = 16384;
    if (envelopeBytes > namespaceCap) {
      throw new CertificateError(
        413,
        `sealed entry is ${envelopeBytes} bytes and exceeds the ${namespaceCap} byte ${this.config.namespace} limit; reduce readers`
      );
    }

    const submitted = await this.chain.submitEnvelope(envelope);
    if (!submitted.receipt_id && !submitted.entry_id) {
      throw new CertificateError(502, "node accepted neither a receipt id nor an entry id");
    }

    return {
      entry_id: newEntryId,
      object_id: objectId,
      data_hash: dataHash,
      receipt_id: submitted.receipt_id,
      block_height: submitted.block_height,
      block_hash: submitted.block_hash,
      entry_hash: submitted.entry_hash,
      manifest_id: "",
      intent_id: "",
      authorized_readers: authorizedReaders,
      envelope_bytes: envelopeBytes,
      amends_entry_id: entry.entry_id,
    };
  }

  private readerPublicKeyFor(readerId: string, sealedMap?: Record<string, string>): string | null {
    const rid = readerId.toLowerCase();
    if (rid === this.config.adminReaderDid.toLowerCase() && this.config.adminReaderPublicKeyHex) {
      return this.config.adminReaderPublicKeyHex;
    }
    const configured = this.config.readers[readerId] ?? this.config.readers[rid];
    if (configured) return configured;
    const didPrefix = "did:key:x25519:";
    if (rid.startsWith(didPrefix)) {
      const fromDid = normalizeX25519PublicKeyHex(rid.slice(didPrefix.length));
      if (fromDid) return fromDid;
    }
    const sealed = sealedMap?.[readerId] ?? sealedMap?.[rid];
    return sealed ? normalizeX25519PublicKeyHex(sealed) : null;
  }
}
