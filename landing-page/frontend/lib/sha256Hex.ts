import { sha256 } from '@noble/hashes/sha2.js';

// Browsers only expose crypto.subtle on HTTPS or loopback, and the onboarding
// site is opened from a phone on a LAN address during testing. noble is pure
// JavaScript, so hashing keeps working there and the login path does not fail
// with "crypto.subtle is undefined".
export function sha256Hex(bytes: Uint8Array): string {
  const digest: Uint8Array = sha256(bytes);
  return Array.from(digest)
    .map((byte: number) => byte.toString(16).padStart(2, '0'))
    .join('');
}
