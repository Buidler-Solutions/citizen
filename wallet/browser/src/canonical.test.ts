import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import { canonicalJson, sha256DigestHex } from './canonical';

describe('canonicalJson', () => {
  it('sorts keys and drops undefined object fields', () => {
    const output = canonicalJson({ z: 1, a: { d: 2, c: 1, omit: undefined }, maybe: undefined });
    expect(output).toBe('{"a":{"c":1,"d":2},"z":1}');
  });

  it('keeps explicit null object values', () => {
    expect(canonicalJson({ keep: 'value', explicit_null: null })).toBe(
      '{"explicit_null":null,"keep":"value"}'
    );
  });

  it('sorts non-ASCII keys by UTF-8 byte order', () => {
    const output = canonicalJson({ 'é': 2, z: 1, '名': 3, Z: 4, a: 5, 'É': 6 });
    expect(output).toBe('{"Z":4,"a":5,"z":1,"É":6,"é":2,"名":3}');
  });

  it('matches the shared protocol conformance vectors', () => {
    const testDir = path.dirname(fileURLToPath(import.meta.url));
    const fixturePath = path.resolve(
      testDir,
      '../../../citizen-protocol/docs/test-vectors/canonical_json_conformance.json'
    );
    const vectors = JSON.parse(readFileSync(fixturePath, 'utf8')) as {
      vectors: Array<{ id: string; input: unknown; expected_canonical_json: string }>;
    };

    expect(vectors.vectors.length).toBeGreaterThan(0);
    for (const vector of vectors.vectors) {
      expect(canonicalJson(vector.input)).toBe(vector.expected_canonical_json);
    }
  });
});

describe('sha256DigestHex', () => {
  it('matches protocol payload field commitment test vector format', async () => {
    const input = {
      namespace: 'identity.citizen',
      schema_version: '1.0.0',
      policy_version: 1,
      entry_id: 'entry-2001',
      fields: [
        {
          field_path: 'claims.address',
          ciphertext_hash: 'sha256:3c8c1af6f9d6e2f6de53726d97cf3dc2e31de4d12888da265fa1f49f8f465f4f',
        },
        {
          field_path: 'claims.national_id',
          ciphertext_hash: 'sha256:d5a2a9d8e5b6822fdd2659ae8354570b5e27f6587f7f8e0ae5d8f6a22ec7c222',
        },
      ],
    };

    const canonical = canonicalJson(input);
    expect(canonical).toBe('{"entry_id":"entry-2001","fields":[{"ciphertext_hash":"sha256:3c8c1af6f9d6e2f6de53726d97cf3dc2e31de4d12888da265fa1f49f8f465f4f","field_path":"claims.address"},{"ciphertext_hash":"sha256:d5a2a9d8e5b6822fdd2659ae8354570b5e27f6587f7f8e0ae5d8f6a22ec7c222","field_path":"claims.national_id"}],"namespace":"identity.citizen","policy_version":1,"schema_version":"1.0.0"}');
    await expect(sha256DigestHex(canonical)).resolves.toBe('sha256:8d37bce43423a6d789cb90d276bb4ef56b39acee526e7fa8fe7bc85afc788731');
  });
});
