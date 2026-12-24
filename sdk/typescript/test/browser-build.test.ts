// @ts-nocheck
// Browser build guard: the auth module must stay free of Node builtins so a web
// app can import it from a bundler without a polyfill layer. This test runs
// against the built ESM output, not the sources.
import assert from "node:assert/strict";
import test from "node:test";
import { readFile } from "node:fs/promises";
import path from "node:path";

const dist = path.join(import.meta.dirname, "..", "dist", "esm");

async function read(module: string): Promise<string> {
  return readFile(path.join(dist, module), "utf8");
}

test("the auth build pulls in no Node builtins", async () => {
  for (const module of ["auth.js", "pqsign.js"]) {
    const text = await read(module);
    assert.ok(!/from\s+["']node:/.test(text), `${module} imports a node: module`);
    assert.ok(!/require\(/.test(text), `${module} uses require()`);
    assert.ok(!/process\./.test(text), `${module} reaches into process`);
  }
});

test("the auth build relies only on browser globals that Node also provides", async () => {
  const text = await read("auth.js");
  assert.match(text, /globalThis\.crypto/);
  assert.match(text, /btoa|atob/);
  assert.ok(typeof globalThis.crypto?.getRandomValues === "function");
  assert.ok(typeof globalThis.crypto?.subtle === "object");
  assert.ok(typeof btoa === "function" && typeof atob === "function");
});

test("the package exposes a browser condition for every entry", async () => {
  const pkg = JSON.parse(
    await readFile(path.join(import.meta.dirname, "..", "package.json"), "utf8")
  );
  for (const [name, entry] of Object.entries(pkg.exports)) {
    assert.equal(entry.browser, entry.import ?? entry.default, `${name} needs a browser target`);
  }
});
