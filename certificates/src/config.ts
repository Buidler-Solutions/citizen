/**
 * Runtime configuration for the certificate app.
 *
 * Mirrors the landing page runtime-envelope contract: the same
 * forms.commitment namespace, the same hybrid X25519+chacha20-poly1305
 * privacy scheme, and the same envelope submit path — but with zero
 * database dependencies: every artifact lives on the chain or in the
 * node's off-chain encrypted object store. The app is fully standalone:
 * no imports from other monorepo apps, no shared packages, node:crypto
 * only.
 */

export interface CertConfig {
  port: number;
  nodeUrl: string;
  apiKey?: string;
  namespace: string;
  action: string;
  author: string;
  filesNamespace: string;
  runtimeKeyHex: string;
  authorX25519PrivateKeyHex: string;
  readers: Record<string, string>;
  maxPdfBytes: number;
  consentTtlSecs: number;
  policyRef: string;
  adminSignerDid: string;
  adminReaderDid: string;
  adminReaderPublicKeyHex: string;
  sessionTtlSecs: number;
  explorerUrl: string;
}

function requiredEnv(name: string): string {
  const value = env(name);
  if (!value) {
    throw new Error(
      `${name} is required; provide 32 random bytes as hex (for example: openssl rand -hex 32)`
    );
  }
  return value;
}

function env(name: string, fallback?: string): string | undefined {
  const raw = process.env[name];
  if (typeof raw !== "string") return fallback;
  const trimmed = raw.trim();
  if (
    trimmed.length > 1 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function parseReaders(raw: string | undefined): Record<string, string> {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const out: Record<string, string> = {};
    for (const [readerId, value] of Object.entries(parsed)) {
      const hex = typeof value === "string" ? value : String((value as { x25519_public_key?: string })?.x25519_public_key ?? "");
      const normalized = hex.replace(/^0x/i, "").toLowerCase();
      if (/^[a-f0-9]{64}$/.test(normalized)) out[readerId] = normalized;
    }
    return out;
  } catch {
    return {};
  }
}

const DEFAULT_ADMIN_SIGNER_DID =
  "did:key:ed25519:f0481295842742b61db58ad33c721f7f61c273e58c837804b5126ea4946b40ad";
const DEFAULT_ADMIN_READER_DID =
  "did:key:x25519:0db0fbd8172fac061e7c1ada32975f5935bf6113168dd3f8a5994492c364ed53";

function readerDidToPublicKeyHex(did: string): string | null {
  const prefix = "did:key:x25519:";
  if (!did.startsWith(prefix)) return null;
  const hex = did.slice(prefix.length).toLowerCase();
  return /^[a-f0-9]{64}$/.test(hex) ? hex : null;
}

export function loadConfig(): CertConfig {
  const runtimeKeyHex = requiredEnv("CERT_RUNTIME_KEY_HEX");
  const readers = parseReaders(env("CERT_READER_X25519_PUBLIC_KEYS_JSON"));
  const adminReaderDid = env("CERT_ADMIN_READER_DID", DEFAULT_ADMIN_READER_DID)!;
  const adminReaderPublicKeyHex =
    env("CERT_ADMIN_READER_X25519_PUBLIC_KEY_HEX") ??
    readerDidToPublicKeyHex(adminReaderDid) ??
    "";
  return {
    port: Number(env("PORT", "7790")),
    nodeUrl: env("CERT_NODE_URL", "http://127.0.0.1:8091")!,
    apiKey: env("CERT_NODE_API_KEY"),
    namespace: env("CERT_NAMESPACE", "forms.commitment")!,
    action: env("CERT_ACTION", "SUBMIT_CERTIFICATE_COMMITMENT")!,
    author: env("CERT_AUTHOR", "forms.commitment")!,
    filesNamespace: env("CERT_FILES_NAMESPACE", "certificates.files")!,
    runtimeKeyHex,
    authorX25519PrivateKeyHex: requiredEnv("CERT_AUTHOR_X25519_PRIVATE_KEY_HEX"),
    readers,
    maxPdfBytes: Number(env("CERT_MAX_PDF_BYTES", String(10 * 1024 * 1024))),
    consentTtlSecs: Number(env("CERT_CONSENT_TTL_SECONDS", String(365 * 86_400))),
    policyRef: env("CERT_POLICY_REF", "policy:certificates:hybrid:v1")!,
    adminSignerDid: env("CERT_ADMIN_SIGNER_DID", DEFAULT_ADMIN_SIGNER_DID)!.toLowerCase(),
    adminReaderDid,
    adminReaderPublicKeyHex,
    sessionTtlSecs: Number(env("CERT_SESSION_TTL_SECONDS", String(12 * 3600))),
    explorerUrl: env("CERT_EXPLORER_URL", "http://127.0.0.1:8885")!.replace(/\/$/, ""),
  };
}
