# PQ wrap WASM module

`crates/pq-wasm` exposes the hybrid X25519 plus ML-KEM-768 DEK wrap as a dependency-free WebAssembly module so hosts without a mature PQ library (the mobile wallet) can reuse the Rust implementation.

## Build

```bash
cargo build --release --target wasm32-unknown-unknown -p citizen-pq-wasm
node scripts/pq_wasm_smoke.mjs
```

The artifact is `target/wasm32-unknown-unknown/release/citizen_pq_wasm.wasm` (about 177 KB, zero imports, exports `memory`, `pq_alloc`, `pq_dealloc`, `pq_wrap`, `pq_unwrap`, `pq_mlkem_public_key`).

## Entropy model

The module imports nothing, so it cannot draw randomness. The host supplies every random value on the `pq_wrap` call: 32 bytes of encapsulation randomness and a 24-byte nonce. Key material also comes from the host as hex seeds, matching the wallet keyring export (`reader_mlkem_private_key_hex` is the 64-byte seed). The crate is built with `default-features = false`, which disables the OS RNG path entirely.

## ABI

All buffers live in the module's linear memory and are allocated with `pq_alloc(len)` and released with `pq_dealloc(ptr, len)`. Return values are byte lengths written to the output buffer, or negative error codes: `-1` invalid input, `-2` wrap failed, `-3` unwrap failed, `-4` output buffer too small.

`pq_wrap(dek, author_secret, reader_x25519_public, reader_mlkem_public_hex, reader_mlkem_public_len, context, context_len, reader_did, reader_did_len, randomness, nonce, out, out_capacity)` writes the hex wrapped DEK (2322 characters).

`pq_unwrap(wrapped_hex, wrapped_len, reader_x25519_secret, reader_mlkem_seed_hex, seed_len, author_x25519_public, context, context_len, reader_did, did_len, out, out_capacity)` writes the hex DEK (64 characters).

`pq_mlkem_public_key(seed_hex, seed_len, out, out_capacity)` writes the 2368-character ML-KEM public key derived from the 64-byte seed. Use it to display or export a reader public key from stored seed material.

Byte arguments are raw 32-byte keys except the hex-string arguments (`reader_mlkem_public_hex`, `wrapped_hex`, `reader_mlkem_seed_hex`) and the UTF-8 `context` and `reader_did` strings.

## Verification

Native tests in the crate unwrap every shared vector from `docs/test-vectors/pq/dek_wrap_hybrid.json`, exercise the C ABI end to end, derive public keys from seeds, and check failure paths. `scripts/pq_wasm_smoke.mjs` instantiates the built artifact with no imports and checks the same vectors plus the deterministic wrap reproduction, so the committed CI job verifies the exact binary consumers load.

## Mobile host

`wallet/mobile/lib/data/services/pq_wrap_service.dart` loads this artifact through `wasm_run_flutter` and implements `pq_unwrap` against the ABI above. `wallet/mobile/assets/pq/citizen_pq_wasm.wasm` is the committed build; `wallet/mobile/scripts/build_pq_wasm.sh` regenerates it after a change to `crates/pq-wasm` or `crates/pqwrap`.

`wallet/mobile/test/pq_wrap_service_test.dart` unwraps the Rust-produced vector from `docs/test-vectors/pq/dek_wrap_hybrid.json` and rejects a wrap presented under the wrong context. Host tests need the runtime binary once (`dart run wasm_run:setup`); device validation on iOS and Android, and hybrid wrap authoring from mobile, are still pending.
