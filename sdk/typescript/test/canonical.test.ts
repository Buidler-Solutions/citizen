// @ts-nocheck
import assert from "node:assert/strict";
import test from "node:test";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { canonicalizeJson, sha256DigestHex } from "../dist/esm/index.js";

function resolveVectorFixturePath(filename) {
  const testDir = path.dirname(fileURLToPath(import.meta.url));
  const candidatePaths = [
    path.resolve(testDir, "../../../docs/test-vectors", filename),
    path.resolve(testDir, "../../../citizen-protocol/docs/test-vectors", filename)
  ];

  const fixturePath = candidatePaths.find((candidate) => existsSync(candidate));
  if (!fixturePath) {
    throw new Error(`Fixture ${filename} not found in expected test-vector directories`);
  }

  return fixturePath;
}

test("canonical JSON conformance vectors match across surfaces", async () => {
  const fixturePath = resolveVectorFixturePath("canonical_json_conformance.json");
  const vectors = JSON.parse(await readFile(fixturePath, "utf8"));

  assert.ok(Array.isArray(vectors.vectors), "vectors must be an array");
  assert.ok(vectors.vectors.length > 0, "vectors must not be empty");

  for (const vector of vectors.vectors) {
    const canonical = canonicalizeJson(vector.input);
    assert.equal(
      canonical,
      vector.expected_canonical_json,
      `canonical mismatch for ${vector.id}`
    );
    assert.equal(
      await sha256DigestHex(canonical),
      vector.expected_sha256,
      `sha256 mismatch for ${vector.id}`
    );
  }
});

test("canonicalizeJson keeps explicit null object values", () => {
  assert.equal(
    canonicalizeJson({ keep: "value", explicit_null: null }),
    '{"explicit_null":null,"keep":"value"}'
  );
});

test("canonicalizeJson sorts non-ASCII keys by UTF-8 byte order", () => {
  const output = canonicalizeJson({ "é": 2, z: 1, "名": 3, Z: 4, a: 5, "É": 6 });
  assert.equal(output, '{"Z":4,"a":5,"z":1,"É":6,"é":2,"名":3}');
});
