#![no_main]

use citizen_pqwrap::{unwrap_dek_hybrid_for_reader, ReaderKeyring};
use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;

fn reader() -> &'static ReaderKeyring {
    static READER: OnceLock<ReaderKeyring> = OnceLock::new();
    READER.get_or_init(|| {
        ReaderKeyring::from_secrets(&"11".repeat(32), &"22".repeat(64)).expect("fixed reader key")
    })
}

fuzz_target!(|data: &[u8]| {
    let wrapped_dek = hex::encode(data);
    let author_x25519 = reader().x25519_public_key().clone();
    let _ = unwrap_dek_hybrid_for_reader(
        &wrapped_dek,
        reader(),
        &author_x25519,
        "entry:fuzz",
        "did:key:ed25519:fuzz",
    );
});
