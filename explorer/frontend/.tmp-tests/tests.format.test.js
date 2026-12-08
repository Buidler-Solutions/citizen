"use strict";
var __importDefault = (this && this.__importDefault) || function (mod) {
    return (mod && mod.__esModule) ? mod : { "default": mod };
};
Object.defineProperty(exports, "__esModule", { value: true });
const node_test_1 = __importDefault(require("node:test"));
const strict_1 = __importDefault(require("node:assert/strict"));
const format_1 = require("./app/lib/format");
(0, node_test_1.default)('toReadableDate returns N/A when timestamp is missing', () => {
    strict_1.default.equal((0, format_1.toReadableDate)(undefined), 'N/A');
    strict_1.default.equal((0, format_1.toReadableDate)(0), 'N/A');
});
(0, node_test_1.default)('toReadableDate returns stable UTC-readable string', () => {
    strict_1.default.equal((0, format_1.toReadableDate)(1710000000), 'Mar 09, 2024, 16:00:00 UTC');
});
(0, node_test_1.default)('shortHash returns N/A when hash is missing', () => {
    strict_1.default.equal((0, format_1.shortHash)(undefined), 'N/A');
});
(0, node_test_1.default)('shortHash returns full value when hash length is already compact', () => {
    const value = 'abc123';
    strict_1.default.equal((0, format_1.shortHash)(value), value);
});
(0, node_test_1.default)('shortHash returns leading and trailing segments for long hashes', () => {
    const hash = '0123456789abcdef0123456789abcdef';
    strict_1.default.equal((0, format_1.shortHash)(hash, 6), '012345...abcdef');
});
(0, node_test_1.default)('signatureScheme reads the label carried by a signature', () => {
    strict_1.default.equal((0, format_1.signatureScheme)('hybrid-ed25519-mldsa65:00ff'), 'hybrid-ed25519-mldsa65');
    strict_1.default.equal((0, format_1.signatureScheme)('slhdsa-128s:00ff'), 'slhdsa-128s');
    strict_1.default.equal((0, format_1.signatureScheme)('ed25519:00ff'), 'ed25519');
});
(0, node_test_1.default)('signatureScheme treats bare hex as legacy Ed25519', () => {
    strict_1.default.equal((0, format_1.signatureScheme)('ab'.repeat(64)), 'ed25519');
});
(0, node_test_1.default)('signatureScheme reports unknown labels instead of guessing', () => {
    strict_1.default.equal((0, format_1.signatureScheme)('rsa-3072:00ff'), 'unknown');
    strict_1.default.equal((0, format_1.signatureScheme)('sig:alice'), 'unknown');
    strict_1.default.equal((0, format_1.signatureScheme)(undefined), 'unknown');
    strict_1.default.equal((0, format_1.signatureScheme)(''), 'unknown');
});
(0, node_test_1.default)('commitProofScheme falls back to legacy ed25519 when unset', () => {
    strict_1.default.equal((0, format_1.commitProofScheme)(null), 'ed25519 (legacy)');
    strict_1.default.equal((0, format_1.commitProofScheme)(undefined), 'ed25519 (legacy)');
    strict_1.default.equal((0, format_1.commitProofScheme)('hybrid-ed25519-mldsa65'), 'hybrid-ed25519-mldsa65');
});
