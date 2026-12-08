import test from 'node:test';
import assert from 'node:assert/strict';
import { commitProofScheme, shortHash, signatureScheme, toReadableDate } from './app/lib/format';

test('toReadableDate returns N/A when timestamp is missing', () => {
  assert.equal(toReadableDate(undefined), 'N/A');
  assert.equal(toReadableDate(0), 'N/A');
});

test('toReadableDate returns stable UTC-readable string', () => {
  assert.equal(
    toReadableDate(1710000000),
    'Mar 09, 2024, 16:00:00 UTC',
  );
});

test('shortHash returns N/A when hash is missing', () => {
  assert.equal(shortHash(undefined), 'N/A');
});

test('shortHash returns full value when hash length is already compact', () => {
  const value = 'abc123';
  assert.equal(shortHash(value), value);
});

test('shortHash returns leading and trailing segments for long hashes', () => {
  const hash = '0123456789abcdef0123456789abcdef';
  assert.equal(shortHash(hash, 6), '012345...abcdef');
});

test('signatureScheme reads the label carried by a signature', () => {
  assert.equal(signatureScheme('hybrid-ed25519-mldsa65:00ff'), 'hybrid-ed25519-mldsa65');
  assert.equal(signatureScheme('slhdsa-128s:00ff'), 'slhdsa-128s');
  assert.equal(signatureScheme('ed25519:00ff'), 'ed25519');
});

test('signatureScheme treats bare hex as legacy Ed25519', () => {
  assert.equal(signatureScheme('ab'.repeat(64)), 'ed25519');
});

test('signatureScheme reports unknown labels instead of guessing', () => {
  assert.equal(signatureScheme('rsa-3072:00ff'), 'unknown');
  assert.equal(signatureScheme('sig:alice'), 'unknown');
  assert.equal(signatureScheme(undefined), 'unknown');
  assert.equal(signatureScheme(''), 'unknown');
});

test('commitProofScheme falls back to legacy ed25519 when unset', () => {
  assert.equal(commitProofScheme(null), 'ed25519 (legacy)');
  assert.equal(commitProofScheme(undefined), 'ed25519 (legacy)');
  assert.equal(commitProofScheme('hybrid-ed25519-mldsa65'), 'hybrid-ed25519-mldsa65');
});
