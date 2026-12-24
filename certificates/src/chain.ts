/**
 * Minimal Citizen node API client for the certificate app.
 *
 * Covers exactly what this app needs:
 *   - POST /api/v1/envelopes/submit     (forms.commitment runtime entry)
 *   - POST /api/v1/entries/submit       (consent receipts, file commits)
 *   - GET  /entries/:namespace          (certificate entry reads)
 *   - POST /api/v1/files/intents        (off-chain encrypted PDF storage)
 *   - PUT  <upload_url>                 (ciphertext upload)
 *   - POST /api/v1/files/commit         (manifest-bound commit)
 *   - POST /api/v1/files/read           (consent-gated read)
 *   - GET  /api/v1/files/local/...      (ciphertext download)
 */

export interface SubmitResult {
  receipt_id?: string;
  block_height?: number;
  block_hash?: string;
  entry_hash?: string;
  entry_id?: string;
}

export interface FileIntent {
  intent_id: string;
  upload: { object_ref: string; upload_url: string; expires_at: number };
}

export class CertChainClient {
  private readonly baseUrl: string;
  private readonly apiKey?: string;

  constructor(baseUrl: string, apiKey?: string) {
    this.baseUrl = baseUrl.replace(/\/$/, "");
    this.apiKey = apiKey;
  }

  private headers(extra: Record<string, string> = {}): Record<string, string> {
    return this.apiKey ? { "x-api-key": this.apiKey, ...extra } : extra;
  }

  private async request<T>(path: string, init?: { method?: string; body?: unknown; headers?: Record<string, string> }): Promise<T> {
    const headers = this.headers(init?.headers);
    if (init?.body !== undefined) headers["Content-Type"] = "application/json";
    const response = await fetch(`${this.baseUrl}${path}`, {
      method: init?.method ?? "GET",
      headers,
      body: init?.body !== undefined ? JSON.stringify(init.body) : undefined,
    });
    const text = await response.text();
    let parsed: unknown;
    try {
      parsed = text ? JSON.parse(text) : {};
    } catch {
      parsed = { raw: text };
    }
    if (!response.ok) {
      const message = (parsed as { error?: string; message?: string }).error
        ?? (parsed as { message?: string }).message
        ?? `HTTP ${response.status} on ${path}`;
      throw new Error(`citizen node: ${message}`);
    }
    return parsed as T;
  }

  async health(): Promise<boolean> {
    try {
      const response = await fetch(`${this.baseUrl}/health`);
      return response.ok;
    } catch {
      return false;
    }
  }

  async submitEnvelope(envelope: unknown): Promise<SubmitResult> {
    const raw = await this.request<Record<string, unknown>>("/api/v1/envelopes/submit", {
      method: "POST",
      body: envelope,
    });
    const receipt = raw.receipt as
      | { receipt_id?: string; finality?: { block_height?: number; block_hash?: string } }
      | undefined;
    const finality = (raw.finality ?? receipt?.finality) as
      | { block_height?: number; block_hash?: string }
      | undefined;
    return {
      entry_id: typeof raw.entry_id === "string" ? raw.entry_id : undefined,
      receipt_id: (typeof raw.receipt_id === "string" ? raw.receipt_id : receipt?.receipt_id) as
        | string
        | undefined,
      block_height: finality?.block_height,
      block_hash: finality?.block_hash,
      entry_hash: typeof raw.entry_hash === "string" ? raw.entry_hash : undefined,
    };
  }

  async latestBlockHeight(): Promise<number> {
    const result = await this.request<{ items?: Array<{ height?: number }> }>("/blocks?limit=1");
    return result.items?.[0]?.height ?? 0;
  }

  async getBlockEntries(height: number): Promise<string[]> {
    const result = await this.request<{
      block?: { entries?: Array<{ entry_id?: string }> };
    }>(`/blocks/${encodeURIComponent(height)}`);
    return (result.block?.entries ?? [])
      .map((entry) => entry.entry_id)
      .filter((id): id is string => typeof id === "string");
  }

  async submitEntry(entry: unknown): Promise<SubmitResult> {
    return this.request("/api/v1/entries/submit", { method: "POST", body: entry });
  }

  async listEntries(namespace: string): Promise<Array<Record<string, unknown>>> {
    const result = await this.request<{ entries?: Array<Record<string, unknown>> }>(
      `/entries/${encodeURIComponent(namespace)}`
    );
    return result.entries ?? [];
  }

  async createFileIntent(body: unknown): Promise<FileIntent> {
    return this.request<FileIntent>("/api/v1/files/intents", { method: "POST", body });
  }

  async uploadCiphertext(uploadUrl: string, bytes: Uint8Array): Promise<{ ciphertext_hash: string }> {
    const url = uploadUrl.startsWith("/") ? `${this.baseUrl}${uploadUrl}` : uploadUrl;
    const response = await fetch(url, {
      method: "PUT",
      headers: this.headers({ "Content-Type": "application/octet-stream" }),
      body: bytes as unknown as BodyInit,
    });
    const text = await response.text();
    if (!response.ok) {
      throw new Error(`citizen node: upload failed HTTP ${response.status}: ${text.slice(0, 200)}`);
    }
    return JSON.parse(text);
  }

  async commitFile(body: unknown, idempotencyKey: string): Promise<{ manifest_id: string; manifest_commitment: string }> {
    return this.request("/api/v1/files/commit", {
      method: "POST",
      body,
      headers: { "idempotency-key": idempotencyKey },
    });
  }

  async readFile(body: unknown): Promise<Record<string, unknown>> {
    return this.request("/api/v1/files/read", { method: "POST", body });
  }

  async downloadCiphertext(path: string): Promise<{ ciphertext_b64: string }> {
    return this.request(path);
  }
}
