"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.toReadableDate = toReadableDate;
exports.shortHash = shortHash;
exports.signatureScheme = signatureScheme;
exports.commitProofScheme = commitProofScheme;
function toReadableDate(epochSeconds) {
    if (!epochSeconds)
        return 'N/A';
    return new Date(epochSeconds * 1000).toLocaleString('en-US', {
        year: 'numeric',
        month: 'short',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
        hour12: false,
        timeZone: 'UTC',
        timeZoneName: 'short',
    });
}
function shortHash(value, visible = 8) {
    if (!value)
        return 'N/A';
    if (value.length <= visible * 2 + 3)
        return value;
    return `${value.slice(0, visible)}...${value.slice(-visible)}`;
}
const KNOWN_SCHEMES = ['ed25519', 'hybrid-ed25519-mldsa65', 'slhdsa-128s'];
/**
 * Reads the scheme label a signature carries. Bare hex signatures predate the
 * label convention and are Ed25519; anything with an unrecognised label is
 * reported as unknown rather than guessed.
 */
function signatureScheme(signature) {
    if (!signature)
        return 'unknown';
    const separator = signature.indexOf(':');
    if (separator <= 0)
        return 'ed25519';
    const label = signature.slice(0, separator);
    return KNOWN_SCHEMES.includes(label) ? label : 'unknown';
}
function commitProofScheme(proofScheme) {
    return proofScheme && proofScheme.length > 0 ? proofScheme : 'ed25519 (legacy)';
}
