use citizen_pqwrap::{
    unwrap_dek_hybrid_for_reader, wrap_dek_hybrid_for_reader_with_entropy, ReaderKeyring,
};
use x25519_dalek::{PublicKey, StaticSecret};

pub const ERROR_INVALID_INPUT: i32 = -1;
pub const ERROR_WRAP_FAILED: i32 = -2;
pub const ERROR_UNWRAP_FAILED: i32 = -3;
pub const ERROR_BUFFER_TOO_SMALL: i32 = -4;
pub const ERROR_SIGN_FAILED: i32 = -5;

pub const DEK_BYTES: usize = 32;
pub const X25519_KEY_BYTES: usize = 32;
pub const ENCAPSULATION_RANDOMNESS_BYTES: usize = 32;
pub const NONCE_BYTES: usize = 24;
pub const WRAPPED_DEK_HEX_BYTES: usize = (1 + 24 + 1088 + 32 + 16) * 2;
pub const DEK_HEX_BYTES: usize = DEK_BYTES * 2;
pub const MLKEM_PUBLIC_KEY_HEX_BYTES: usize = 1184 * 2;

pub struct WrapInput<'a> {
    pub dek: &'a [u8; DEK_BYTES],
    pub author_x25519_secret: &'a [u8; X25519_KEY_BYTES],
    pub reader_x25519_public: &'a [u8; X25519_KEY_BYTES],
    pub reader_mlkem_public_key_hex: &'a str,
    pub wrap_context: &'a str,
    pub reader_did: &'a str,
    pub encapsulation_randomness: &'a [u8; ENCAPSULATION_RANDOMNESS_BYTES],
    pub nonce: &'a [u8; NONCE_BYTES],
}

pub struct UnwrapInput<'a> {
    pub wrapped_dek_hex: &'a str,
    pub reader_x25519_secret: &'a [u8; X25519_KEY_BYTES],
    pub reader_mlkem_seed_hex: &'a str,
    pub author_x25519_public: &'a [u8; X25519_KEY_BYTES],
    pub wrap_context: &'a str,
    pub reader_did: &'a str,
}

pub fn wrap_dek(input: WrapInput) -> Result<String, String> {
    let author_secret = StaticSecret::from(*input.author_x25519_secret);
    let reader_public = PublicKey::from(*input.reader_x25519_public);
    wrap_dek_hybrid_for_reader_with_entropy(
        input.dek,
        &author_secret,
        &reader_public,
        input.reader_mlkem_public_key_hex,
        input.wrap_context,
        input.reader_did,
        input.encapsulation_randomness,
        input.nonce,
    )
    .map_err(|err| err.to_string())
}

pub fn unwrap_dek(input: UnwrapInput) -> Result<String, String> {
    let reader_secret_hex = hex::encode(input.reader_x25519_secret);
    let keyring = ReaderKeyring::from_secrets(&reader_secret_hex, input.reader_mlkem_seed_hex)
        .map_err(|err| err.to_string())?;
    let author_public = PublicKey::from(*input.author_x25519_public);
    let dek = unwrap_dek_hybrid_for_reader(
        input.wrapped_dek_hex,
        &keyring,
        &author_public,
        input.wrap_context,
        input.reader_did,
    )
    .map_err(|err| err.to_string())?;
    Ok(hex::encode(dek))
}

pub fn mlkem_public_key_from_seed(seed_hex: &str) -> Result<String, String> {
    let keyring = ReaderKeyring::from_secrets(&"00".repeat(32), seed_hex)
        .map_err(|err| err.to_string())?;
    Ok(keyring.mlkem_public_key_hex())
}

unsafe fn read_slice<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(ERROR_INVALID_INPUT);
    }
    Ok(std::slice::from_raw_parts(ptr, len))
}

unsafe fn read_array<const N: usize>(ptr: *const u8) -> Result<[u8; N], i32> {
    let bytes = read_slice(ptr, N)?;
    let mut out = [0u8; N];
    out.copy_from_slice(bytes);
    Ok(out)
}

unsafe fn read_str<'a>(ptr: *const u8, len: usize) -> Result<&'a str, i32> {
    std::str::from_utf8(read_slice(ptr, len)?).map_err(|_| ERROR_INVALID_INPUT)
}

unsafe fn write_out(ptr: *mut u8, capacity: usize, data: &[u8]) -> i32 {
    if data.len() > capacity {
        return ERROR_BUFFER_TOO_SMALL;
    }
    if data.is_empty() {
        return 0;
    }
    if ptr.is_null() {
        return ERROR_INVALID_INPUT;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
    data.len() as i32
}

#[no_mangle]
pub extern "C" fn pq_alloc(len: usize) -> *mut u8 {
    let mut buffer = vec![0u8; len].into_boxed_slice();
    let ptr = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    ptr
}

#[no_mangle]
pub extern "C" fn pq_dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let _ = Box::from_raw(std::slice::from_raw_parts_mut(ptr, len));
    }
}

#[no_mangle]
pub unsafe extern "C" fn pq_wrap(
    dek_ptr: *const u8,
    author_secret_ptr: *const u8,
    reader_x25519_public_ptr: *const u8,
    reader_mlkem_public_ptr: *const u8,
    reader_mlkem_public_len: usize,
    context_ptr: *const u8,
    context_len: usize,
    reader_did_ptr: *const u8,
    reader_did_len: usize,
    randomness_ptr: *const u8,
    nonce_ptr: *const u8,
    out_ptr: *mut u8,
    out_capacity: usize,
) -> i32 {
    let dek = match read_array::<DEK_BYTES>(dek_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let author_secret = match read_array::<X25519_KEY_BYTES>(author_secret_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_public = match read_array::<X25519_KEY_BYTES>(reader_x25519_public_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_mlkem_public_hex = match read_str(reader_mlkem_public_ptr, reader_mlkem_public_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let context = match read_str(context_ptr, context_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_did = match read_str(reader_did_ptr, reader_did_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let randomness = match read_array::<ENCAPSULATION_RANDOMNESS_BYTES>(randomness_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let nonce = match read_array::<NONCE_BYTES>(nonce_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };

    let wrapped = match wrap_dek(WrapInput {
        dek: &dek,
        author_x25519_secret: &author_secret,
        reader_x25519_public: &reader_public,
        reader_mlkem_public_key_hex: reader_mlkem_public_hex,
        wrap_context: context,
        reader_did,
        encapsulation_randomness: &randomness,
        nonce: &nonce,
    }) {
        Ok(value) => value,
        Err(_) => return ERROR_WRAP_FAILED,
    };

    write_out(out_ptr, out_capacity, wrapped.as_bytes())
}

#[no_mangle]
pub unsafe extern "C" fn pq_unwrap(
    wrapped_ptr: *const u8,
    wrapped_len: usize,
    reader_x25519_secret_ptr: *const u8,
    reader_mlkem_seed_ptr: *const u8,
    reader_mlkem_seed_len: usize,
    author_x25519_public_ptr: *const u8,
    context_ptr: *const u8,
    context_len: usize,
    reader_did_ptr: *const u8,
    reader_did_len: usize,
    out_ptr: *mut u8,
    out_capacity: usize,
) -> i32 {
    let wrapped_hex = match read_str(wrapped_ptr, wrapped_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_secret = match read_array::<X25519_KEY_BYTES>(reader_x25519_secret_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_mlkem_seed_hex = match read_str(reader_mlkem_seed_ptr, reader_mlkem_seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let author_public = match read_array::<X25519_KEY_BYTES>(author_x25519_public_ptr) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let context = match read_str(context_ptr, context_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let reader_did = match read_str(reader_did_ptr, reader_did_len) {
        Ok(value) => value,
        Err(code) => return code,
    };

    let dek_hex = match unwrap_dek(UnwrapInput {
        wrapped_dek_hex: wrapped_hex,
        reader_x25519_secret: &reader_secret,
        reader_mlkem_seed_hex,
        author_x25519_public: &author_public,
        wrap_context: context,
        reader_did,
    }) {
        Ok(value) => value,
        Err(_) => return ERROR_UNWRAP_FAILED,
    };

    write_out(out_ptr, out_capacity, dek_hex.as_bytes())
}

#[no_mangle]
pub unsafe extern "C" fn pq_mlkem_public_key(
    seed_ptr: *const u8,
    seed_len: usize,
    out_ptr: *mut u8,
    out_capacity: usize,
) -> i32 {
    let seed_hex = match read_str(seed_ptr, seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let public_hex = match mlkem_public_key_from_seed(seed_hex) {
        Ok(value) => value,
        Err(_) => return ERROR_INVALID_INPUT,
    };
    write_out(out_ptr, out_capacity, public_hex.as_bytes())
}

// Hybrid login keys. Wallet logins can carry an Ed25519 + ML-DSA-65 signature so
// a quantum computer cannot forge a session for a stolen identity. The domain is
// supplied by the caller so the relay and the wallet stay in step, and the
// signature layout is the shared pqsign wire format.
pub const HYBRID_LOGIN_DOMAIN: &str = "citizen.login.v1";
pub const HYBRID_PUBLIC_KEY_HEX_BYTES: usize = (citizen_pqsign::ED25519_PUBLIC_KEY_BYTES
    + citizen_pqsign::MLDSA65_PUBLIC_KEY_BYTES)
    * 2;
pub const HYBRID_SIGNATURE_HEX_BYTES: usize =
    citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL.len() + 1 + citizen_pqsign::HYBRID_SIGNATURE_BYTES * 2;

pub fn hybrid_public_key_hex(
    ed25519_seed_hex: &str,
    mldsa_seed_hex: &str,
) -> Result<String, String> {
    let key = citizen_pqsign::HybridSigningKey::from_seeds(ed25519_seed_hex, mldsa_seed_hex)
        .map_err(|err| err.to_string())?;
    Ok(key.verifying_key().public_key_hex())
}

pub fn hybrid_login_signature(
    ed25519_seed_hex: &str,
    mldsa_seed_hex: &str,
    domain: &str,
    message: &str,
) -> Result<String, String> {
    let key = citizen_pqsign::HybridSigningKey::from_seeds(ed25519_seed_hex, mldsa_seed_hex)
        .map_err(|err| err.to_string())?;
    Ok(citizen_pqsign::sign_hybrid(&key, domain, message.as_bytes()))
}

#[no_mangle]
pub unsafe extern "C" fn pq_hybrid_public_key(
    ed25519_seed_ptr: *const u8,
    ed25519_seed_len: usize,
    mldsa_seed_ptr: *const u8,
    mldsa_seed_len: usize,
    out_ptr: *mut u8,
    out_capacity: usize,
) -> i32 {
    let ed25519_seed_hex = match read_str(ed25519_seed_ptr, ed25519_seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let mldsa_seed_hex = match read_str(mldsa_seed_ptr, mldsa_seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let public_hex = match hybrid_public_key_hex(ed25519_seed_hex, mldsa_seed_hex) {
        Ok(value) => value,
        Err(_) => return ERROR_INVALID_INPUT,
    };
    write_out(out_ptr, out_capacity, public_hex.as_bytes())
}

#[no_mangle]
pub unsafe extern "C" fn pq_hybrid_sign(
    ed25519_seed_ptr: *const u8,
    ed25519_seed_len: usize,
    mldsa_seed_ptr: *const u8,
    mldsa_seed_len: usize,
    domain_ptr: *const u8,
    domain_len: usize,
    message_ptr: *const u8,
    message_len: usize,
    out_ptr: *mut u8,
    out_capacity: usize,
) -> i32 {
    let ed25519_seed_hex = match read_str(ed25519_seed_ptr, ed25519_seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let mldsa_seed_hex = match read_str(mldsa_seed_ptr, mldsa_seed_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let domain = match read_str(domain_ptr, domain_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let message = match read_str(message_ptr, message_len) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let signature = match hybrid_login_signature(ed25519_seed_hex, mldsa_seed_hex, domain, message)
    {
        Ok(value) => value,
        Err(_) => return ERROR_SIGN_FAILED,
    };
    write_out(out_ptr, out_capacity, signature.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_array<const N: usize>(hex_value: &str) -> [u8; N] {
        let bytes = hex::decode(hex_value).expect("hex");
        let mut out = [0u8; N];
        out.copy_from_slice(&bytes);
        out
    }

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../docs/test-vectors/pq/dek_wrap_hybrid.json"
        ))
        .expect("valid vectors")
    }

    #[test]
    fn unwraps_every_shared_vector() {
        let document = vectors();
        for vector in document["vectors"].as_array().expect("vectors") {
            let wrapped = vector["expected_wrapped_dek_hex"]
                .as_str()
                .expect("wrapped dek");
            let reader_secret: [u8; X25519_KEY_BYTES] =
                hex_array(vector["reader_x25519_secret_hex"].as_str().expect("secret"));
            let author_public_hex = match vector["author_x25519_public_key_hex"].as_str() {
                Some(value) => value.to_string(),
                None => {
                    let secret: [u8; X25519_KEY_BYTES] =
                        hex_array(vector["author_x25519_secret_hex"].as_str().expect("secret"));
                    hex::encode(PublicKey::from(&StaticSecret::from(secret)).as_bytes())
                }
            };
            let author_public: [u8; X25519_KEY_BYTES] = hex_array(&author_public_hex);

            let dek_hex = unwrap_dek(UnwrapInput {
                wrapped_dek_hex: wrapped,
                reader_x25519_secret: &reader_secret,
                reader_mlkem_seed_hex: vector["reader_mlkem_seed_hex"]
                    .as_str()
                    .expect("seed"),
                author_x25519_public: &author_public,
                wrap_context: vector["wrap_context"].as_str().expect("context"),
                reader_did: vector["reader_did"].as_str().expect("did"),
            })
            .expect("unwrap vector");

            assert_eq!(dek_hex, vector["dek_hex"].as_str().expect("dek"));
        }
    }

    #[test]
    fn wraps_and_unwraps_through_the_c_abi() {
        let vector = &vectors()["vectors"][0];
        let dek: [u8; DEK_BYTES] = [0x0bu8; DEK_BYTES];
        let author_secret: [u8; X25519_KEY_BYTES] = [0x31u8; X25519_KEY_BYTES];
        let author_public = PublicKey::from(&StaticSecret::from(author_secret));
        let reader_secret: [u8; X25519_KEY_BYTES] =
            hex_array(vector["reader_x25519_secret_hex"].as_str().expect("secret"));
        let reader_public = PublicKey::from(&StaticSecret::from(reader_secret));
        let mlkem_public_hex = vector["reader_mlkem_public_key_hex"]
            .as_str()
            .expect("mlkem public");
        let seed_hex = vector["reader_mlkem_seed_hex"].as_str().expect("seed");
        let context = "abi-test:reader";
        let reader_did = "did:key:x25519:abi-test";
        let randomness = [0x41u8; ENCAPSULATION_RANDOMNESS_BYTES];
        let nonce = [0x42u8; NONCE_BYTES];

        unsafe {
            let wrapped_capacity = WRAPPED_DEK_HEX_BYTES;
            let wrapped_ptr = pq_alloc(wrapped_capacity);
            assert!(!wrapped_ptr.is_null());
            let mlkem_public_ptr = pq_alloc(mlkem_public_hex.len());
            std::ptr::copy_nonoverlapping(
                mlkem_public_hex.as_ptr(),
                mlkem_public_ptr,
                mlkem_public_hex.len(),
            );
            let context_ptr = pq_alloc(context.len());
            std::ptr::copy_nonoverlapping(context.as_ptr(), context_ptr, context.len());
            let did_ptr = pq_alloc(reader_did.len());
            std::ptr::copy_nonoverlapping(reader_did.as_ptr(), did_ptr, reader_did.len());

            let wrapped_len = pq_wrap(
                dek.as_ptr(),
                author_secret.as_ptr(),
                reader_public.as_bytes().as_ptr(),
                mlkem_public_ptr,
                mlkem_public_hex.len(),
                context_ptr,
                context.len(),
                did_ptr,
                reader_did.len(),
                randomness.as_ptr(),
                nonce.as_ptr(),
                wrapped_ptr,
                wrapped_capacity,
            );
            assert_eq!(wrapped_len, WRAPPED_DEK_HEX_BYTES as i32);
            let wrapped_hex = std::str::from_utf8(std::slice::from_raw_parts(
                wrapped_ptr,
                wrapped_len as usize,
            ))
            .expect("wrapped hex");

            let dek_capacity = DEK_HEX_BYTES;
            let dek_ptr = pq_alloc(dek_capacity);
            let seed_ptr = pq_alloc(seed_hex.len());
            std::ptr::copy_nonoverlapping(seed_hex.as_ptr(), seed_ptr, seed_hex.len());

            let dek_len = pq_unwrap(
                wrapped_ptr,
                wrapped_len as usize,
                reader_secret.as_ptr(),
                seed_ptr,
                seed_hex.len(),
                author_public.as_bytes().as_ptr(),
                context_ptr,
                context.len(),
                did_ptr,
                reader_did.len(),
                dek_ptr,
                dek_capacity,
            );
            assert_eq!(dek_len, DEK_HEX_BYTES as i32);
            let dek_hex = std::str::from_utf8(std::slice::from_raw_parts(
                dek_ptr,
                dek_len as usize,
            ))
            .expect("dek hex");
            assert_eq!(dek_hex, hex::encode(dek));

            pq_dealloc(dek_ptr, dek_capacity);
            pq_dealloc(seed_ptr, seed_hex.len());
            pq_dealloc(wrapped_ptr, wrapped_capacity);
            pq_dealloc(mlkem_public_ptr, mlkem_public_hex.len());
            pq_dealloc(context_ptr, context.len());
            pq_dealloc(did_ptr, reader_did.len());
        }
    }

    #[test]
    fn derives_mlkem_public_key_from_seed() {
        let vector = &vectors()["vectors"][0];
        let public_hex = mlkem_public_key_from_seed(
            vector["reader_mlkem_seed_hex"].as_str().expect("seed"),
        )
        .expect("public key");
        assert_eq!(
            public_hex,
            vector["reader_mlkem_public_key_hex"]
                .as_str()
                .expect("public")
        );
    }

    #[test]
    fn rejects_short_wire_and_bad_inputs() {
        let vector = &vectors()["vectors"][0];
        let reader_secret: [u8; X25519_KEY_BYTES] =
            hex_array(vector["reader_x25519_secret_hex"].as_str().expect("secret"));
        let author_public: [u8; X25519_KEY_BYTES] = [0x11u8; X25519_KEY_BYTES];

        assert!(unwrap_dek(UnwrapInput {
            wrapped_dek_hex: "0011",
            reader_x25519_secret: &reader_secret,
            reader_mlkem_seed_hex: vector["reader_mlkem_seed_hex"]
                .as_str()
                .expect("seed"),
            author_x25519_public: &author_public,
            wrap_context: "context",
            reader_did: "did",
        })
        .is_err());

        assert!(wrap_dek(WrapInput {
            dek: &[0u8; DEK_BYTES],
            author_x25519_secret: &[0u8; X25519_KEY_BYTES],
            reader_x25519_public: &[0u8; X25519_KEY_BYTES],
            reader_mlkem_public_key_hex: "deadbeef",
            wrap_context: "context",
            reader_did: "did",
            encapsulation_randomness: &[0u8; ENCAPSULATION_RANDOMNESS_BYTES],
            nonce: &[0u8; NONCE_BYTES],
        })
        .is_err());
    }

    #[test]
    fn hybrid_public_key_matches_pqsign_layout() {
        let ed25519_seed = "11".repeat(32);
        let mldsa_seed = "22".repeat(32);
        let public_hex = hybrid_public_key_hex(&ed25519_seed, &mldsa_seed).expect("public key");
        assert_eq!(public_hex.len(), HYBRID_PUBLIC_KEY_HEX_BYTES);
        let key = citizen_pqsign::HybridSigningKey::from_seeds(&ed25519_seed, &mldsa_seed)
            .expect("keyring");
        assert_eq!(public_hex, key.verifying_key().public_key_hex());
    }

    #[test]
    fn hybrid_login_signature_verifies_and_addresses_the_classical_half() {
        let ed25519_seed = "33".repeat(32);
        let mldsa_seed = "44".repeat(32);
        let message = "Citizen Wallet Login\nNonce: abcd";
        let signature =
            hybrid_login_signature(&ed25519_seed, &mldsa_seed, HYBRID_LOGIN_DOMAIN, message)
                .expect("signature");
        assert_eq!(signature.len(), HYBRID_SIGNATURE_HEX_BYTES);
        assert!(signature.starts_with("hybrid-ed25519-mldsa65:"));

        let key = citizen_pqsign::HybridSigningKey::from_seeds(&ed25519_seed, &mldsa_seed)
            .expect("keyring");
        citizen_pqsign::verify_hybrid(
            &key.verifying_key(),
            HYBRID_LOGIN_DOMAIN,
            message.as_bytes(),
            &signature,
        )
        .expect("signature verifies");

        citizen_pqsign::verify_hybrid(
            &key.verifying_key(),
            "citizen.other.v1",
            message.as_bytes(),
            &signature,
        )
        .expect_err("domain separation must be enforced");
    }

    #[test]
    fn hybrid_login_rejects_bad_seed_lengths() {
        assert!(hybrid_public_key_hex("11", &"22".repeat(32)).is_err());
        assert!(hybrid_login_signature(
            &"33".repeat(32),
            "44",
            HYBRID_LOGIN_DOMAIN,
            "message"
        )
        .is_err());
    }
}
