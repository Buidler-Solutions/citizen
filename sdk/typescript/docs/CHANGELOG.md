# Changelog

## 0.1.0 - 2026-12-08

- Ed25519Signer emits `ed25519:<hex>` signatures, matching the wallet and node encoding.
- Canonical JSON key ordering uses UTF-8 byte order, matching the protocol implementation.
- New ESM-only `pqkem` subpath with hybrid X25519 plus ML-KEM-768 DEK wrapping and reader keyrings.

## 0.1.0 - 2026-04-23

- No user-facing SDK changes recorded.

All notable changes to `@citizen-protocol/typescript-sdk` are tracked here.

## 0.1.0 - 2026-04-23

- TypeScript-first SDK baseline with generated declaration output and dual ESM/CJS artifacts.
- Public API report tooling and release-gate automation (`api:report`, `api:check`, `release:check`).
- Live builder smoke path (`smoke:live`) that exercises signed envelope submission and receipt polling against a running node.
- Changelog automation scripts (`changelog:generate`, `changelog:check`) added for release readiness.
