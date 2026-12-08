#![no_main]

use citizen_crypto::{parse_signature_for_scheme, split_signature_scheme};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok((scheme, payload)) = split_signature_scheme(text.as_ref()) {
        let _ = parse_signature_for_scheme(scheme, payload);
    }
});
