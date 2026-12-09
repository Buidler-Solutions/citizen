'use client';

import { useParams } from 'next/navigation';
import { useEffect, useState } from 'react';

const BACKEND = process.env.NEXT_PUBLIC_EXPLORER_BACKEND_URL ?? 'http://127.0.0.1:4444';
const NODE_RUNTIME = process.env.NEXT_PUBLIC_NODE_RUNTIME_URL ?? 'http://127.0.0.1:8081';

async function copyText(value: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(value);
      return true;
    }
  } catch {
    // fall through to the legacy path
  }
  try {
    const area = document.createElement('textarea');
    area.value = value;
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.focus();
    area.select();
    const copied = document.execCommand('copy');
    document.body.removeChild(area);
    return copied;
  } catch {
    return false;
  }
}

type EntryLookup = {
  entry_id: string;
  block_height: number;
  namespace: string;
};

export default function EntryPage() {
  const { id } = useParams<{ id: string }>();
  const [entry, setEntry] = useState<EntryLookup | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [entryJson, setEntryJson] = useState<string | null>(null);
  const [copyStatus, setCopyStatus] = useState<string | null>(null);

  useEffect(() => {
    if (!id) return;
    fetch(`${BACKEND.replace(/\/$/, '')}/entries/lookup/${encodeURIComponent(id)}`, { cache: 'no-store' })
      .then(async (res) => {
        if (!res.ok) throw new Error(`Not found (${res.status})`);
        const body = await res.json();
        if (body?.data?.entry_id) {
          setEntry(body.data);
        } else {
          throw new Error('Entry not found');
        }
      })
      .catch((err) => setError(err instanceof Error ? err.message : 'Lookup failed'));
  }, [id]);

  useEffect(() => {
    if (!entry) return;
    let cancelled = false;
    fetch(`${NODE_RUNTIME.replace(/\/$/, '')}/blocks/${entry.block_height}`, { cache: 'no-store' })
      .then(async (res) => {
        if (!res.ok) throw new Error(`Block fetch failed (${res.status})`);
        const body = await res.json();
        const block = body?.block ?? body;
        const found = (block?.entries ?? []).find(
          (candidate: { entry_id?: string }) => candidate.entry_id === entry.entry_id,
        );
        if (!found) throw new Error('Entry is not present in the reported block');
        if (!cancelled) setEntryJson(JSON.stringify(found, null, 2));
      })
      .catch((err) => {
        if (!cancelled) setCopyStatus(err instanceof Error ? err.message : 'Could not load entry JSON');
      });
    return () => {
      cancelled = true;
    };
  }, [entry]);

  const onCopyJson = async () => {
    if (!entryJson) return;
    const copied = await copyText(entryJson);
    setCopyStatus(
      copied
        ? 'Entry JSON copied to the clipboard.'
        : 'Clipboard is blocked on this http origin. Select the JSON below and copy manually, or use the wallet "Fetch from chain" option.',
    );
  };

  if (error) {
    return (
      <div style={{ padding: 40 }}>
        <h2>Entry not found</h2>
        <p className="meta-text">{error}</p>
        <a href="/" style={{ color: 'var(--accent)' }}>← Explorer Home</a>
      </div>
    );
  }

  if (!entry) {
    return <div style={{ padding: 40 }}><p>Looking up entry…</p></div>;
  }

  return (
    <div style={{ padding: 40 }}>
      <h2>Entry Lookup</h2>
      <div className="card" style={{ marginTop: 16, maxWidth: 640 }}>
        <div style={{ display: 'grid', gap: 8 }}>
          <div>
            <span className="meta-text">Entry ID</span>
            <div className="mono" style={{ wordBreak: 'break-all' }}>{entry.entry_id}</div>
          </div>
          <div>
            <span className="meta-text">Namespace</span>
            <div>{entry.namespace}</div>
          </div>
          <div>
            <span className="meta-text">Block</span>
            <div>
              <a href={`/blocks/${entry.block_height}`} style={{ color: 'var(--accent)', fontWeight: 600 }}>
                #{entry.block_height}
              </a>
            </div>
          </div>
        </div>
      </div>
      <div className="card" style={{ marginTop: 16, maxWidth: 960 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
          <h3 style={{ margin: 0 }}>Raw entry JSON</h3>
          <button
            type="button"
            onClick={() => { void onCopyJson(); }}
            disabled={!entryJson}
            style={{
              padding: '6px 14px',
              borderRadius: 8,
              border: '1px solid var(--accent)',
              background: 'transparent',
              color: 'var(--accent)',
              fontWeight: 600,
              cursor: entryJson ? 'pointer' : 'not-allowed',
            }}
          >
            Copy entry JSON
          </button>
          {copyStatus ? <span className="meta-text" style={{ fontSize: 12 }}>{copyStatus}</span> : null}
        </div>
        {entryJson ? (
          <pre
            className="mono"
            style={{
              marginTop: 12,
              padding: 12,
              borderRadius: 8,
              background: 'rgba(255,255,255,0.04)',
              maxHeight: 420,
              overflow: 'auto',
              fontSize: 12,
              userSelect: 'text',
              whiteSpace: 'pre-wrap',
              wordBreak: 'break-all',
            }}
          >
            {entryJson}
          </pre>
        ) : (
          <p className="meta-text" style={{ marginTop: 8 }}>Loading entry JSON…</p>
        )}
      </div>
      <p style={{ marginTop: 16 }}>
        <a href="/" style={{ color: 'var(--accent)' }}>← Explorer Home</a>
      </p>
    </div>
  );
}
