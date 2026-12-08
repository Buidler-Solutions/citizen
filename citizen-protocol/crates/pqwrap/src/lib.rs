use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use ml_kem::kem::Seed as MlKemSeed;
use ml_kem::{Decapsulate, FromSeed, KeyExport, MlKem768};
#[cfg(feature = "os-rng")]
use rand::{rngs::OsRng, TryRngCore};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

#[derive(Debug)]
pub enum PqWrapError {
    Crypto(String),
    Validation(String),
}

impl PqWrapError {
    pub fn crypto<E: std::fmt::Display>(err: E) -> Self {
        PqWrapError::Crypto(err.to_string())
    }

    pub fn validation<E: std::fmt::Display>(err: E) -> Self {
        PqWrapError::Validation(err.to_string())
    }
}

impl std::fmt::Display for PqWrapError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PqWrapError::Crypto(message) => write!(formatter, "crypto error: {message}"),
            PqWrapError::Validation(message) => write!(formatter, "validation failed: {message}"),
        }
    }
}

impl std::error::Error for PqWrapError {}

#[cfg(feature = "protocol-errors")]
impl From<PqWrapError> for citizen_types::ProtocolError {
    fn from(err: PqWrapError) -> Self {
        match err {
            PqWrapError::Crypto(message) => citizen_types::ProtocolError::CryptoError(message),
            PqWrapError::Validation(message) => {
                citizen_types::ProtocolError::ValidationFailed(message)
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, PqWrapError>;

pub const HYBRID_KEM_WRAP_ALGORITHM: &str = "x25519-mlkem768-hkdfsha256-xchacha20poly1305";
pub const HYBRID_KEM_WRAP_VERSION: u8 = 2;
pub const MLKEM768_CIPHERTEXT_BYTES: usize = 1088;
pub const MLKEM768_PUBLIC_KEY_BYTES: usize = 1184;
pub const MLKEM768_SEED_BYTES: usize = 64;

const HYBRID_WRAP_INFO_PREFIX: &str = "citizen.pq.wrap.v1";
const XCHACHA_NONCE_BYTES: usize = 24;
const XCHACHA_TAG_BYTES: usize = 16;
const WRAP_KEY_BYTES: usize = 32;

#[cfg(feature = "os-rng")]
fn fill_random(dest: &mut [u8]) {
    let mut rng = OsRng;
    rng.try_fill_bytes(dest)
        .expect("os randomness source unavailable");
}

#[cfg(not(feature = "os-rng"))]
fn fill_random(_dest: &mut [u8]) {
    panic!("os randomness is unavailable in this build; supply entropy from the host");
}

pub fn generate_dek() -> [u8; 32] {
    let mut dek = [0u8; 32];
    fill_random(&mut dek);
    dek
}

pub fn wrap_dek_for_reader(
    dek: &[u8],
    author_secret: &StaticSecret,
    reader_pubkey: &PublicKey,
    wrap_context: &str,
) -> Result<String> {
    let shared_secret = author_secret.diffie_hellman(reader_pubkey);
    let key_material = Sha256::digest(shared_secret.as_bytes());
    let cipher = XChaCha20Poly1305::new_from_slice(&key_material)
        .map_err(|err| PqWrapError::crypto(format!("invalid wrap key material: {err}")))?;

    let mut nonce_input = Vec::with_capacity(
        shared_secret.as_bytes().len() + dek.len() + wrap_context.as_bytes().len(),
    );
    nonce_input.extend_from_slice(shared_secret.as_bytes());
    nonce_input.extend_from_slice(dek);
    nonce_input.extend_from_slice(wrap_context.as_bytes());
    let nonce_digest = Sha256::digest(&nonce_input);
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&nonce_digest[..24]);

    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), dek)
        .map_err(|err| PqWrapError::crypto(format!("failed to wrap DEK: {err}")))?;

    let mut wrapped = Vec::with_capacity(24 + ciphertext.len());
    wrapped.extend_from_slice(&nonce);
    wrapped.extend_from_slice(&ciphertext);
    Ok(hex::encode(wrapped))
}

pub fn unwrap_dek_for_reader(
    wrapped_dek: &str,
    reader_secret: &StaticSecret,
    author_pubkey: &PublicKey,
) -> Result<[u8; 32]> {
    let wrapped = hex::decode(wrapped_dek)
        .map_err(|err| PqWrapError::crypto(format!("invalid wrapped DEK hex: {err}")))?;
    if wrapped.len() <= 24 {
        return Err(PqWrapError::crypto(
            "wrapped DEK must include nonce and ciphertext".to_string(),
        ));
    }
    let (nonce, ciphertext) = wrapped.split_at(24);
    let shared_secret = reader_secret.diffie_hellman(author_pubkey);
    let key_material = Sha256::digest(shared_secret.as_bytes());
    let cipher = XChaCha20Poly1305::new_from_slice(&key_material)
        .map_err(|err| PqWrapError::crypto(format!("invalid unwrap key material: {err}")))?;
    let dek = cipher
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|err| PqWrapError::crypto(format!("failed to unwrap DEK: {err}")))?;
    let dek_len = dek.len();
    dek.try_into().map_err(|_| {
        PqWrapError::crypto(format!(
            "invalid DEK length after unwrap: expected 32 bytes, got {dek_len}"
        ))
    })
}

fn hybrid_wrap_key(
    shared_x25519: &[u8; 32],
    shared_mlkem: &[u8],
    ct_mlkem: &[u8],
    wrap_context: &str,
    reader_did: &str,
) -> Result<[u8; WRAP_KEY_BYTES]> {
    let mut ikm = Vec::with_capacity(shared_x25519.len() + shared_mlkem.len() + ct_mlkem.len());
    ikm.extend_from_slice(shared_x25519);
    ikm.extend_from_slice(shared_mlkem);
    ikm.extend_from_slice(ct_mlkem);

    let mut info = Vec::with_capacity(
        HYBRID_WRAP_INFO_PREFIX.len() + wrap_context.len() + reader_did.len() + 2,
    );
    info.extend_from_slice(HYBRID_WRAP_INFO_PREFIX.as_bytes());
    info.push(0);
    info.extend_from_slice(wrap_context.as_bytes());
    info.push(0);
    info.extend_from_slice(reader_did.as_bytes());

    let hkdf = Hkdf::<Sha256>::new(None, &ikm);
    let mut wrap_key = [0u8; WRAP_KEY_BYTES];
    hkdf.expand(&info, &mut wrap_key)
        .map_err(|err| PqWrapError::crypto(format!("failed to derive hybrid wrap key: {err}")))?;
    Ok(wrap_key)
}

pub struct ReaderKeyring {
    x25519_secret: StaticSecret,
    x25519_public: PublicKey,
    mlkem_seed: Zeroizing<[u8; MLKEM768_SEED_BYTES]>,
    mlkem_decapsulation: ml_kem::DecapsulationKey<MlKem768>,
    mlkem_encapsulation: ml_kem::EncapsulationKey<MlKem768>,
}

impl ReaderKeyring {
    pub fn generate() -> Self {
        let mut x25519_seed = [0u8; 32];
        fill_random(&mut x25519_seed);
        let x25519_secret = StaticSecret::from(x25519_seed);
        let x25519_public = PublicKey::from(&x25519_secret);

        let mut mlkem_seed = Zeroizing::new([0u8; MLKEM768_SEED_BYTES]);
        fill_random(mlkem_seed.as_mut());
        let seed = MlKemSeed::<MlKem768>::try_from(mlkem_seed.as_slice())
            .expect("ml-kem seed length is fixed");
        let (mlkem_decapsulation, mlkem_encapsulation) = MlKem768::from_seed(&seed);

        Self {
            x25519_secret,
            x25519_public,
            mlkem_seed,
            mlkem_decapsulation,
            mlkem_encapsulation,
        }
    }

    pub fn from_secrets(
        x25519_secret_hex: &str,
        mlkem_seed_hex: &str,
    ) -> Result<Self> {
        let x25519_bytes = hex::decode(x25519_secret_hex).map_err(|err| {
            PqWrapError::crypto(format!("invalid reader x25519 secret hex: {err}"))
        })?;
        let x25519_secret = parse_x25519_secret_bytes(&x25519_bytes)?;
        let x25519_public = PublicKey::from(&x25519_secret);

        let seed_bytes = hex::decode(mlkem_seed_hex).map_err(|err| {
            PqWrapError::crypto(format!("invalid reader ML-KEM seed hex: {err}"))
        })?;
        if seed_bytes.len() != MLKEM768_SEED_BYTES {
            return Err(PqWrapError::crypto(format!(
                "invalid reader ML-KEM seed length: expected {MLKEM768_SEED_BYTES} bytes, got {}",
                seed_bytes.len()
            )));
        }
        let mut mlkem_seed = Zeroizing::new([0u8; MLKEM768_SEED_BYTES]);
        mlkem_seed.copy_from_slice(&seed_bytes);
        let seed = MlKemSeed::<MlKem768>::try_from(mlkem_seed.as_slice())
            .expect("ml-kem seed length is fixed");
        let (mlkem_decapsulation, mlkem_encapsulation) = MlKem768::from_seed(&seed);

        Ok(Self {
            x25519_secret,
            x25519_public,
            mlkem_seed,
            mlkem_decapsulation,
            mlkem_encapsulation,
        })
    }

    pub fn x25519_secret(&self) -> &StaticSecret {
        &self.x25519_secret
    }

    pub fn x25519_public_key(&self) -> &PublicKey {
        &self.x25519_public
    }

    pub fn mlkem_encapsulation_key(&self) -> &ml_kem::EncapsulationKey<MlKem768> {
        &self.mlkem_encapsulation
    }

    pub fn x25519_public_key_hex(&self) -> String {
        hex::encode(self.x25519_public.as_bytes())
    }

    pub fn x25519_secret_hex(&self) -> String {
        hex::encode(self.x25519_secret.to_bytes())
    }

    pub fn mlkem_public_key_hex(&self) -> String {
        hex::encode(self.mlkem_encapsulation.to_bytes())
    }

    pub fn mlkem_private_key_hex(&self) -> String {
        hex::encode(self.mlkem_seed.as_slice())
    }
}

fn parse_x25519_secret_bytes(bytes: &[u8]) -> Result<StaticSecret> {
    let secret: [u8; 32] = bytes.try_into().map_err(|_| {
        PqWrapError::crypto(format!(
            "invalid x25519 secret length: expected 32 bytes, got {}",
            bytes.len()
        ))
    })?;
    Ok(StaticSecret::from(secret))
}

pub fn parse_mlkem_encapsulation_key(encoded_hex: &str) -> Result<ml_kem::EncapsulationKey<MlKem768>> {
    let bytes = hex::decode(encoded_hex).map_err(|err| {
        PqWrapError::crypto(format!("invalid ML-KEM encapsulation key hex: {err}"))
    })?;
    if bytes.len() != MLKEM768_PUBLIC_KEY_BYTES {
        return Err(PqWrapError::crypto(format!(
            "invalid ML-KEM encapsulation key length: expected {MLKEM768_PUBLIC_KEY_BYTES} bytes, got {}",
            bytes.len()
        )));
    }
    let encoded = ml_kem::Key::<ml_kem::EncapsulationKey<MlKem768>>::try_from(bytes.as_slice())
        .expect("ml-kem encapsulation key length is fixed");
    ml_kem::EncapsulationKey::<MlKem768>::new(&encoded)
        .map_err(|_| PqWrapError::crypto("invalid ML-KEM encapsulation key encoding".to_string()))
}

pub fn wrap_dek_hybrid_for_reader(
    dek: &[u8],
    author_x25519_secret: &StaticSecret,
    reader_x25519_pubkey: &PublicKey,
    reader_mlkem_public_key_hex: &str,
    wrap_context: &str,
    reader_did: &str,
) -> Result<String> {
    let mut encapsulation_randomness = [0u8; 32];
    fill_random(&mut encapsulation_randomness);
    let mut nonce = [0u8; XCHACHA_NONCE_BYTES];
    fill_random(&mut nonce);
    wrap_dek_hybrid_for_reader_with_entropy(
        dek,
        author_x25519_secret,
        reader_x25519_pubkey,
        reader_mlkem_public_key_hex,
        wrap_context,
        reader_did,
        &encapsulation_randomness,
        &nonce,
    )
}

pub fn wrap_dek_hybrid_for_reader_with_entropy(
    dek: &[u8],
    author_x25519_secret: &StaticSecret,
    reader_x25519_pubkey: &PublicKey,
    reader_mlkem_public_key_hex: &str,
    wrap_context: &str,
    reader_did: &str,
    encapsulation_randomness: &[u8; 32],
    nonce: &[u8; XCHACHA_NONCE_BYTES],
) -> Result<String> {
    let reader_mlkem_pubkey = parse_mlkem_encapsulation_key(reader_mlkem_public_key_hex)?;
    let shared_x25519 = author_x25519_secret.diffie_hellman(reader_x25519_pubkey);
    let m = ml_kem::B32::from(*encapsulation_randomness);
    let (ct_mlkem, shared_mlkem) = reader_mlkem_pubkey.encapsulate_deterministic(&m);
    if ct_mlkem.len() != MLKEM768_CIPHERTEXT_BYTES {
        return Err(PqWrapError::crypto(format!(
            "unexpected ML-KEM ciphertext length: expected {MLKEM768_CIPHERTEXT_BYTES} bytes, got {}",
            ct_mlkem.len()
        )));
    }

    let wrap_key = hybrid_wrap_key(
        shared_x25519.as_bytes(),
        shared_mlkem.as_slice(),
        ct_mlkem.as_slice(),
        wrap_context,
        reader_did,
    )?;
    let cipher = XChaCha20Poly1305::new_from_slice(&wrap_key)
        .map_err(|err| PqWrapError::crypto(format!("invalid hybrid wrap key material: {err}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(nonce), dek)
        .map_err(|err| PqWrapError::crypto(format!("failed to wrap DEK with hybrid KEM: {err}")))?;

    let mut wrapped = Vec::with_capacity(
        1 + XCHACHA_NONCE_BYTES + ct_mlkem.len() + ciphertext.len(),
    );
    wrapped.push(HYBRID_KEM_WRAP_VERSION);
    wrapped.extend_from_slice(nonce);
    wrapped.extend_from_slice(ct_mlkem.as_slice());
    wrapped.extend_from_slice(&ciphertext);
    Ok(hex::encode(wrapped))
}

pub fn unwrap_dek_hybrid_for_reader(
    wrapped_dek: &str,
    reader_keyring: &ReaderKeyring,
    author_x25519_pubkey: &PublicKey,
    wrap_context: &str,
    reader_did: &str,
) -> Result<[u8; 32]> {
    let wrapped = hex::decode(wrapped_dek)
        .map_err(|err| PqWrapError::crypto(format!("invalid hybrid wrapped DEK hex: {err}")))?;
    let minimum_len = 1 + XCHACHA_NONCE_BYTES + MLKEM768_CIPHERTEXT_BYTES + XCHACHA_TAG_BYTES;
    if wrapped.len() < minimum_len {
        return Err(PqWrapError::crypto(format!(
            "hybrid wrapped DEK is too short: expected at least {minimum_len} bytes, got {}",
            wrapped.len()
        )));
    }
    let version = wrapped[0];
    if version != HYBRID_KEM_WRAP_VERSION {
        return Err(PqWrapError::crypto(format!(
            "unsupported hybrid wrapped DEK version: {version}"
        )));
    }
    let nonce = &wrapped[1..1 + XCHACHA_NONCE_BYTES];
    let ct_start = 1 + XCHACHA_NONCE_BYTES;
    let ct_end = ct_start + MLKEM768_CIPHERTEXT_BYTES;
    let ct_mlkem = &wrapped[ct_start..ct_end];
    let ciphertext = &wrapped[ct_end..];

    let shared_x25519 = reader_keyring
        .x25519_secret
        .diffie_hellman(author_x25519_pubkey);
    let shared_mlkem = reader_keyring
        .mlkem_decapsulation
        .decapsulate_slice(ct_mlkem)
        .map_err(|_| PqWrapError::crypto("invalid ML-KEM ciphertext length".to_string()))?;

    let wrap_key = hybrid_wrap_key(
        shared_x25519.as_bytes(),
        shared_mlkem.as_slice(),
        ct_mlkem,
        wrap_context,
        reader_did,
    )?;
    let cipher = XChaCha20Poly1305::new_from_slice(&wrap_key)
        .map_err(|err| PqWrapError::crypto(format!("invalid hybrid wrap key material: {err}")))?;
    let dek = cipher
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|err| PqWrapError::crypto(format!("failed to unwrap hybrid DEK: {err}")))?;
    let dek_len = dek.len();
    dek.try_into().map_err(|_| {
        PqWrapError::crypto(format!(
            "invalid DEK length after hybrid unwrap: expected 32 bytes, got {dek_len}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::{
        unwrap_dek_for_reader, unwrap_dek_hybrid_for_reader, wrap_dek_for_reader,
        wrap_dek_hybrid_for_reader, wrap_dek_hybrid_for_reader_with_entropy, ReaderKeyring,
        HYBRID_KEM_WRAP_VERSION, MLKEM768_CIPHERTEXT_BYTES,
    };
    use x25519_dalek::{PublicKey, StaticSecret};

    #[test]
    fn wrap_dek_is_deterministic_for_same_inputs() {
        let author_secret = StaticSecret::from([3u8; 32]);
        let reader_secret = StaticSecret::from([7u8; 32]);
        let reader_public = PublicKey::from(&reader_secret);
        let dek = [9u8; 32];

        let first = wrap_dek_for_reader(&dek, &author_secret, &reader_public, "entry-a:reader-a")
            .expect("first wrap should succeed");
        let second = wrap_dek_for_reader(&dek, &author_secret, &reader_public, "entry-a:reader-a")
            .expect("second wrap should succeed");

        assert_eq!(first, second);

        let unwrapped =
            unwrap_dek_for_reader(&first, &reader_secret, &PublicKey::from(&author_secret))
                .expect("unwrap should succeed");
        assert_eq!(unwrapped, dek);
    }

    #[test]
    fn wrap_dek_changes_when_context_changes() {
        let author_secret = StaticSecret::from([5u8; 32]);
        let reader_secret = StaticSecret::from([8u8; 32]);
        let reader_public = PublicKey::from(&reader_secret);
        let dek = [1u8; 32];

        let wrap_a = wrap_dek_for_reader(&dek, &author_secret, &reader_public, "entry-a:reader-a")
            .expect("wrap_a should succeed");
        let wrap_b = wrap_dek_for_reader(&dek, &author_secret, &reader_public, "entry-b:reader-a")
            .expect("wrap_b should succeed");

        assert_ne!(wrap_a, wrap_b);
    }

    fn hybrid_test_fixture() -> (StaticSecret, ReaderKeyring, [u8; 32], String, String) {
        let author_secret = StaticSecret::from([0x33; 32]);
        let keyring = ReaderKeyring::from_secrets(
            &hex::encode([0x77u8; 32]),
            &hex::encode([0x44u8; 64]),
        )
        .expect("reader keyring from fixed secrets");
        let dek = [0x09u8; 32];
        let reader_did = format!("did:key:x25519:{}", keyring.x25519_public_key_hex());
        let wrap_context = format!("22222222-2222-2222-2222-222222222222:{reader_did}");
        (author_secret, keyring, dek, wrap_context, reader_did)
    }

    #[test]
    fn hybrid_wrap_dek_round_trips() {
        let (author_secret, keyring, dek, wrap_context, reader_did) = hybrid_test_fixture();
        let wrapped = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            &keyring.mlkem_public_key_hex(),
            &wrap_context,
            &reader_did,
        )
        .expect("hybrid wrap should succeed");

        let bytes = hex::decode(&wrapped).expect("wrapped hex");
        assert_eq!(bytes[0], HYBRID_KEM_WRAP_VERSION);
        assert_eq!(
            bytes.len(),
            1 + 24 + MLKEM768_CIPHERTEXT_BYTES + 32 + 16,
            "wire format must be version || nonce || mlkem ciphertext || ciphertext"
        );

        let unwrapped = unwrap_dek_hybrid_for_reader(
            &wrapped,
            &keyring,
            &PublicKey::from(&author_secret),
            &wrap_context,
            &reader_did,
        )
        .expect("hybrid unwrap should succeed");
        assert_eq!(unwrapped, dek);
    }

    #[test]
    fn hybrid_wrap_uses_random_entropy() {
        let (author_secret, keyring, dek, wrap_context, reader_did) = hybrid_test_fixture();
        let first = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            &keyring.mlkem_public_key_hex(),
            &wrap_context,
            &reader_did,
        )
        .expect("first wrap");
        let second = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            &keyring.mlkem_public_key_hex(),
            &wrap_context,
            &reader_did,
        )
        .expect("second wrap");

        assert_ne!(first, second, "hybrid wraps must use fresh randomness");
        for wrapped in [first, second] {
            let unwrapped = unwrap_dek_hybrid_for_reader(
                &wrapped,
                &keyring,
                &PublicKey::from(&author_secret),
                &wrap_context,
                &reader_did,
            )
            .expect("both wraps unwrap");
            assert_eq!(unwrapped, dek);
        }
    }

    #[test]
    fn hybrid_wrap_rejects_wrong_context_reader_and_keyring() {
        let (author_secret, keyring, dek, wrap_context, reader_did) = hybrid_test_fixture();
        let wrapped = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            &keyring.mlkem_public_key_hex(),
            &wrap_context,
            &reader_did,
        )
        .expect("hybrid wrap");

        let author_public = PublicKey::from(&author_secret);
        assert!(
            unwrap_dek_hybrid_for_reader(
                &wrapped,
                &keyring,
                &author_public,
                "different-context",
                &reader_did,
            )
            .is_err(),
            "context mismatch must fail"
        );
        assert!(
            unwrap_dek_hybrid_for_reader(
                &wrapped,
                &keyring,
                &author_public,
                &wrap_context,
                "did:key:x25519:other-reader",
            )
            .is_err(),
            "reader did mismatch must fail"
        );

        let other_keyring = ReaderKeyring::generate();
        assert!(
            unwrap_dek_hybrid_for_reader(
                &wrapped,
                &other_keyring,
                &author_public,
                &wrap_context,
                &reader_did,
            )
            .is_err(),
            "wrong reader keyring must fail"
        );
    }

    #[test]
    fn hybrid_wrap_detects_tampering_in_every_segment() {
        let (author_secret, keyring, dek, wrap_context, reader_did) = hybrid_test_fixture();
        let wrapped = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            &keyring.mlkem_public_key_hex(),
            &wrap_context,
            &reader_did,
        )
        .expect("hybrid wrap");
        let author_public = PublicKey::from(&author_secret);
        let mut bytes = hex::decode(&wrapped).expect("wrapped hex");

        let tamper_offsets = [0usize, 3, 1 + 24 + 10, bytes.len() - 1];
        for offset in tamper_offsets {
            let original = bytes[offset];
            bytes[offset] ^= 0x01;
            let tampered = hex::encode(&bytes);
            assert!(
                unwrap_dek_hybrid_for_reader(
                    &tampered,
                    &keyring,
                    &author_public,
                    &wrap_context,
                    &reader_did,
                )
                .is_err(),
                "tampering at offset {offset} must fail"
            );
            bytes[offset] = original;
        }
    }

    #[test]
    fn hybrid_wrap_rejects_malformed_encodings() {
        let (_, keyring, dek, wrap_context, reader_did) = hybrid_test_fixture();
        let author_secret = StaticSecret::from([0x33; 32]);
        let author_public = PublicKey::from(&author_secret);

        assert!(unwrap_dek_hybrid_for_reader(
            "not-hex",
            &keyring,
            &author_public,
            &wrap_context,
            &reader_did,
        )
        .is_err());

        let short = hex::encode([0u8; 40]);
        assert!(unwrap_dek_hybrid_for_reader(
            &short,
            &keyring,
            &author_public,
            &wrap_context,
            &reader_did,
        )
        .is_err());

        assert!(
            wrap_dek_hybrid_for_reader(
                &dek,
                &author_secret,
                keyring.x25519_public_key(),
                "00112233",
                &wrap_context,
                &reader_did,
            )
            .is_err(),
            "invalid ML-KEM public key length must fail"
        );
    }

    #[test]
    fn reader_keyring_round_trips_through_hex() {
        let keyring = ReaderKeyring::generate();
        let restored = ReaderKeyring::from_secrets(
            &keyring.x25519_secret_hex(),
            &keyring.mlkem_private_key_hex(),
        )
        .expect("restore keyring");

        assert_eq!(
            restored.x25519_public_key_hex(),
            keyring.x25519_public_key_hex()
        );
        assert_eq!(restored.mlkem_public_key_hex(), keyring.mlkem_public_key_hex());
        assert_eq!(
            restored.mlkem_private_key_hex(),
            keyring.mlkem_private_key_hex()
        );

        let author_secret = StaticSecret::from([0x21u8; 32]);
        let dek = [0x0au8; 32];
        let wrapped = wrap_dek_hybrid_for_reader(
            &dek,
            &author_secret,
            restored.x25519_public_key(),
            &restored.mlkem_public_key_hex(),
            "context",
            "did:key:x25519:restored",
        )
        .expect("wrap for restored keyring");
        let unwrapped = unwrap_dek_hybrid_for_reader(
            &wrapped,
            &restored,
            &PublicKey::from(&author_secret),
            "context",
            "did:key:x25519:restored",
        )
        .expect("unwrap with restored keyring");
        assert_eq!(unwrapped, dek);
    }

    #[test]
    fn legacy_wrap_remains_supported_next_to_hybrid() {
        let author_secret = StaticSecret::from([0x31u8; 32]);
        let keyring = ReaderKeyring::generate();
        let dek = [0x0bu8; 32];

        let legacy = wrap_dek_for_reader(
            &dek,
            &author_secret,
            keyring.x25519_public_key(),
            "entry-legacy:reader",
        )
        .expect("legacy wrap");
        let unwrapped = unwrap_dek_for_reader(
            &legacy,
            keyring.x25519_secret(),
            &PublicKey::from(&author_secret),
        )
        .expect("legacy unwrap still works");
        assert_eq!(unwrapped, dek);
        assert_eq!(
            legacy.len(),
            (24 + 32 + 16) * 2,
            "legacy wire format is nonce || ciphertext || tag"
        );
    }

    #[test]
    fn hybrid_wrap_vectors_match_and_interop() {
        let document: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/test-vectors/pq/dek_wrap_hybrid.json"
        ))
        .expect("valid hybrid wrap vectors");
        let vectors = document["vectors"].as_array().expect("vector list");
        assert!(!vectors.is_empty(), "expected at least one vector");

        for vector in vectors {
            let vector_id = vector["id"].as_str().expect("vector id");
            let keyring = ReaderKeyring::from_secrets(
                vector["reader_x25519_secret_hex"]
                    .as_str()
                    .expect("reader secret"),
                vector["reader_mlkem_seed_hex"]
                    .as_str()
                    .expect("reader mlkem seed"),
            )
            .expect("reader keyring");
            let dek: [u8; 32] = hex::decode(vector["dek_hex"].as_str().expect("dek"))
                .expect("dek hex")
                .try_into()
                .expect("dek length");
            let wrap_context = vector["wrap_context"].as_str().expect("wrap context");
            let reader_did = vector["reader_did"].as_str().expect("reader did");
            let expected_wrapped_dek = vector["expected_wrapped_dek_hex"]
                .as_str()
                .expect("expected wrapped dek");

            let (author_secret, author_public) = match (
                vector["author_x25519_secret_hex"].as_str(),
                vector["author_x25519_public_key_hex"].as_str(),
            ) {
                (Some(secret_hex), _) => {
                    let secret = StaticSecret::from(
                        <[u8; 32]>::try_from(hex::decode(secret_hex).expect("author secret hex"))
                            .expect("author secret length"),
                    );
                    let public = PublicKey::from(&secret);
                    (Some(secret), public)
                }
                (None, Some(public_hex)) => {
                    let public_bytes =
                        hex::decode(public_hex).expect("author public key hex");
                    let bytes: [u8; 32] = public_bytes
                        .as_slice()
                        .try_into()
                        .expect("author public key length");
                    (None, PublicKey::from(bytes))
                }
                (None, None) => panic!("vector {vector_id} needs author key material"),
            };

            if let (Some(author_secret), Some(randomness_hex), Some(nonce_hex)) = (
                author_secret.as_ref(),
                vector["mlkem_encapsulation_randomness_hex"].as_str(),
                vector["nonce_hex"].as_str(),
            ) {
                let encapsulation_randomness: [u8; 32] =
                    hex::decode(randomness_hex)
                        .expect("encapsulation randomness hex")
                        .try_into()
                        .expect("encapsulation randomness length");
                let nonce: [u8; 24] = hex::decode(nonce_hex)
                    .expect("nonce hex")
                    .try_into()
                    .expect("nonce length");
                let wrapped = wrap_dek_hybrid_for_reader_with_entropy(
                    &dek,
                    author_secret,
                    keyring.x25519_public_key(),
                    &keyring.mlkem_public_key_hex(),
                    wrap_context,
                    reader_did,
                    &encapsulation_randomness,
                    &nonce,
                )
                .expect("deterministic hybrid wrap");
                assert_eq!(
                    wrapped, expected_wrapped_dek,
                    "deterministic wrap mismatch for {vector_id}"
                );
            }

            let unwrapped = unwrap_dek_hybrid_for_reader(
                expected_wrapped_dek,
                &keyring,
                &author_public,
                wrap_context,
                reader_did,
            )
            .expect("vector unwrap");
            assert_eq!(unwrapped, dek, "unwrap mismatch for {vector_id}");
        }
    }

}
