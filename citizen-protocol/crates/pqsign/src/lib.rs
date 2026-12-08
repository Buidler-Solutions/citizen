use ed25519_dalek::{
    Signature as Ed25519Signature, Signer as Ed25519Signer, SigningKey as Ed25519SigningKey,
    VerifyingKey as Ed25519VerifyingKey,
};
use ml_dsa::{
    signature::Keypair as MlDsaKeypair, KeyExport, KeyInit, MlDsa65, Seed as MlDsaSeed,
    Signature as MlDsaSignature, SignatureEncoding as MlDsaSignatureEncoding,
    Signer as MlDsaSigner, SigningKey as MlDsaSigningKey, Verifier as MlDsaVerifier,
    VerifyingKey as MlDsaVerifyingKey,
};
use slh_dsa::{
    Sha2_128s as SlhDsaParams, Signature as SlhDsaSignature, SigningKey as SlhDsaKey,
    VerifyingKey as SlhDsaVerifyingKeyInner,
};
use zeroize::Zeroizing;

pub const HYBRID_SIGNATURE_SCHEME_LABEL: &str = "hybrid-ed25519-mldsa65";
pub const HYBRID_SIGNATURE_DOMAIN: &str = "citizen.sig.v1";
pub const PREVOTE_SIGNING_DOMAIN: &str = "citizen.prevote.v1";
pub const COMMIT_PROOF_SIGNING_DOMAIN: &str = "citizen.commit.v1";
pub const MANIFEST_SIGNING_DOMAIN: &str = "citizen.manifest.v1";
pub const HANDSHAKE_SIGNING_DOMAIN: &str = "citizen.handshake.v1";
pub const SLH_DSA_SIGNATURE_SCHEME_LABEL: &str = "slhdsa-128s";
pub const SLH_DSA_SIGNING_DOMAIN: &str = "citizen.checkpoint.v1";
pub const SLH_DSA_SEED_BYTES: usize = 16;
pub const SLH_DSA_KEYGEN_SEED_BYTES: usize = SLH_DSA_SEED_BYTES * 3;
pub const SLH_DSA_PUBLIC_KEY_BYTES: usize = 32;
pub const SLH_DSA_SIGNATURE_BYTES: usize = 7856;
pub const ED25519_SEED_BYTES: usize = 32;
pub const MLDSA65_SEED_BYTES: usize = 32;
pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;
pub const MLDSA65_PUBLIC_KEY_BYTES: usize = 1952;
pub const ED25519_SIGNATURE_BYTES: usize = 64;
pub const MLDSA65_SIGNATURE_BYTES: usize = 3309;
pub const HYBRID_PUBLIC_KEY_BYTES: usize = ED25519_PUBLIC_KEY_BYTES + MLDSA65_PUBLIC_KEY_BYTES;
pub const HYBRID_SIGNATURE_BYTES: usize = ED25519_SIGNATURE_BYTES + MLDSA65_SIGNATURE_BYTES;

#[derive(Debug)]
pub enum PqSignError {
    Crypto(String),
    Validation(String),
}

impl PqSignError {
    pub fn crypto<E: std::fmt::Display>(err: E) -> Self {
        PqSignError::Crypto(err.to_string())
    }

    pub fn validation<E: std::fmt::Display>(err: E) -> Self {
        PqSignError::Validation(err.to_string())
    }
}

impl std::fmt::Display for PqSignError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PqSignError::Crypto(message) => write!(formatter, "crypto error: {message}"),
            PqSignError::Validation(message) => write!(formatter, "validation failed: {message}"),
        }
    }
}

impl std::error::Error for PqSignError {}

#[cfg(feature = "protocol-errors")]
impl From<PqSignError> for citizen_types::ProtocolError {
    fn from(err: PqSignError) -> Self {
        match err {
            PqSignError::Crypto(message) => citizen_types::ProtocolError::CryptoError(message),
            PqSignError::Validation(message) => {
                citizen_types::ProtocolError::ValidationFailed(message)
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, PqSignError>;

#[cfg(feature = "os-rng")]
fn fill_random(dest: &mut [u8]) {
    let mut rng = rand::rngs::OsRng;
    rand::TryRngCore::try_fill_bytes(&mut rng, dest).expect("os randomness source unavailable");
}

#[cfg(not(feature = "os-rng"))]
fn fill_random(_dest: &mut [u8]) {
    panic!("os randomness is unavailable in this build; supply seeds from the host");
}

pub struct HybridSigningKey {
    ed25519: Ed25519SigningKey,
    mldsa: MlDsaSigningKey<MlDsa65>,
    ed25519_seed: Zeroizing<[u8; ED25519_SEED_BYTES]>,
    mldsa_seed: Zeroizing<[u8; MLDSA65_SEED_BYTES]>,
}

#[derive(Clone)]
pub struct HybridVerifyingKey {
    ed25519: Ed25519VerifyingKey,
    mldsa: MlDsaVerifyingKey<MlDsa65>,
}

impl HybridSigningKey {
    pub fn generate() -> Self {
        let mut ed25519_seed = [0u8; ED25519_SEED_BYTES];
        fill_random(&mut ed25519_seed);
        let mut mldsa_seed = [0u8; MLDSA65_SEED_BYTES];
        fill_random(&mut mldsa_seed);
        Self::from_seed_bytes(&ed25519_seed, &mldsa_seed)
    }

    pub fn from_seeds(ed25519_seed_hex: &str, mldsa_seed_hex: &str) -> Result<Self> {
        let ed25519_seed = decode_fixed::<ED25519_SEED_BYTES>(ed25519_seed_hex, "ed25519 seed")?;
        let mldsa_seed = decode_fixed::<MLDSA65_SEED_BYTES>(mldsa_seed_hex, "ML-DSA-65 seed")?;
        Ok(Self::from_seed_bytes(&ed25519_seed, &mldsa_seed))
    }

    fn from_seed_bytes(
        ed25519_seed: &[u8; ED25519_SEED_BYTES],
        mldsa_seed: &[u8; MLDSA65_SEED_BYTES],
    ) -> Self {
        let seed = MlDsaSeed::from(*mldsa_seed);
        Self {
            ed25519: Ed25519SigningKey::from_bytes(ed25519_seed),
            mldsa: MlDsaSigningKey::from_seed(&seed),
            ed25519_seed: Zeroizing::new(*ed25519_seed),
            mldsa_seed: Zeroizing::new(*mldsa_seed),
        }
    }

    pub fn verifying_key(&self) -> HybridVerifyingKey {
        HybridVerifyingKey {
            ed25519: self.ed25519.verifying_key(),
            mldsa: self.mldsa.verifying_key(),
        }
    }

    pub fn ed25519_seed_hex(&self) -> String {
        hex::encode(self.ed25519_seed.as_slice())
    }

    pub fn mldsa_seed_hex(&self) -> String {
        hex::encode(self.mldsa_seed.as_slice())
    }
}

impl HybridVerifyingKey {
    pub fn from_public_keys(ed25519_public_hex: &str, mldsa_public_hex: &str) -> Result<Self> {
        let ed25519_bytes =
            decode_fixed::<ED25519_PUBLIC_KEY_BYTES>(ed25519_public_hex, "ed25519 public key")?;
        let ed25519 = Ed25519VerifyingKey::from_bytes(&ed25519_bytes)
            .map_err(|err| PqSignError::validation(format!("invalid ed25519 public key: {err}")))?;

        let mldsa_bytes =
            decode_fixed::<MLDSA65_PUBLIC_KEY_BYTES>(mldsa_public_hex, "ML-DSA-65 public key")?;
        let mldsa_encoded =
            ml_dsa::EncodedVerifyingKey::<MlDsa65>::try_from(mldsa_bytes.as_slice())
                .map_err(|_| PqSignError::validation("invalid ML-DSA-65 public key length"))?;
        let mldsa = MlDsaVerifyingKey::<MlDsa65>::new(&mldsa_encoded);

        Ok(Self { ed25519, mldsa })
    }

    pub fn from_public_key_hex(public_key_hex: &str) -> Result<Self> {
        let bytes = hex::decode(public_key_hex).map_err(|err| {
            PqSignError::validation(format!("invalid hybrid public key hex: {err}"))
        })?;
        if bytes.len() != HYBRID_PUBLIC_KEY_BYTES {
            return Err(PqSignError::validation(format!(
                "invalid hybrid public key length: expected {HYBRID_PUBLIC_KEY_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        Self::from_public_keys(
            &hex::encode(&bytes[..ED25519_PUBLIC_KEY_BYTES]),
            &hex::encode(&bytes[ED25519_PUBLIC_KEY_BYTES..]),
        )
    }

    pub fn ed25519_public_key_hex(&self) -> String {
        hex::encode(self.ed25519.as_bytes())
    }

    pub fn mldsa_public_key_hex(&self) -> String {
        hex::encode(self.mldsa.to_bytes().as_slice())
    }

    pub fn public_key_hex(&self) -> String {
        let mut bytes = Vec::with_capacity(HYBRID_PUBLIC_KEY_BYTES);
        bytes.extend_from_slice(self.ed25519.as_bytes());
        bytes.extend_from_slice(self.mldsa.to_bytes().as_slice());
        hex::encode(bytes)
    }

    pub fn to_did(&self) -> String {
        format!(
            "did:key:{HYBRID_SIGNATURE_SCHEME_LABEL}:{}",
            self.public_key_hex()
        )
    }

    pub fn from_did(did: &str) -> Result<Self> {
        let prefix = format!("did:key:{HYBRID_SIGNATURE_SCHEME_LABEL}:");
        let encoded = did.strip_prefix(&prefix).ok_or_else(|| {
            PqSignError::validation(format!(
                "unsupported hybrid DID method: expected prefix {prefix}"
            ))
        })?;
        Self::from_public_key_hex(encoded)
    }
}

pub fn prevote_signing_message(height: u64, block_hash: &str, validator_id: &str) -> String {
    serde_json::json!({
        "block_hash": block_hash,
        "height": height,
        "validator_id": validator_id,
    })
    .to_string()
}

pub fn commit_proof_signing_message(height: u64, block_hash: &str) -> String {
    serde_json::json!({
        "block_hash": block_hash,
        "height": height,
    })
    .to_string()
}

pub fn hybrid_signing_preimage(domain: &str, message: &[u8]) -> Vec<u8> {
    let mut preimage = Vec::with_capacity(
        domain.len() + HYBRID_SIGNATURE_SCHEME_LABEL.len() + message.len() + 2,
    );
    preimage.extend_from_slice(domain.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(HYBRID_SIGNATURE_SCHEME_LABEL.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(message);
    preimage
}

pub fn sign_hybrid(key: &HybridSigningKey, domain: &str, message: &[u8]) -> String {
    let preimage = hybrid_signing_preimage(domain, message);
    let ed25519_signature = key.ed25519.sign(&preimage);
    let mldsa_signature = key.mldsa.sign(&preimage);

    let mut bytes = Vec::with_capacity(HYBRID_SIGNATURE_BYTES);
    bytes.extend_from_slice(&ed25519_signature.to_bytes());
    bytes.extend_from_slice(mldsa_signature.to_bytes().as_slice());
    format!("{HYBRID_SIGNATURE_SCHEME_LABEL}:{}", hex::encode(bytes))
}

pub fn parse_hybrid_signature(
    signature: &str,
) -> Result<(Ed25519Signature, MlDsaSignature<MlDsa65>)> {
    let prefix = format!("{HYBRID_SIGNATURE_SCHEME_LABEL}:");
    let encoded = signature.strip_prefix(&prefix).ok_or_else(|| {
        PqSignError::validation(format!(
            "unsupported hybrid signature label: expected prefix {prefix}"
        ))
    })?;
    let bytes = hex::decode(encoded)
        .map_err(|err| PqSignError::validation(format!("invalid hybrid signature hex: {err}")))?;
    if bytes.len() != HYBRID_SIGNATURE_BYTES {
        return Err(PqSignError::validation(format!(
            "invalid hybrid signature length: expected {HYBRID_SIGNATURE_BYTES} bytes, got {}",
            bytes.len()
        )));
    }

    let ed25519_bytes: [u8; ED25519_SIGNATURE_BYTES] = bytes[..ED25519_SIGNATURE_BYTES]
        .try_into()
        .expect("ed25519 signature slice length");
    let ed25519_signature = Ed25519Signature::from_bytes(&ed25519_bytes);
    let mldsa_signature = MlDsaSignature::<MlDsa65>::try_from(&bytes[ED25519_SIGNATURE_BYTES..])
        .map_err(|_| PqSignError::validation("invalid ML-DSA-65 signature encoding"))?;

    Ok((ed25519_signature, mldsa_signature))
}

pub fn verify_hybrid(
    verifying_key: &HybridVerifyingKey,
    domain: &str,
    message: &[u8],
    signature: &str,
) -> Result<()> {
    let (ed25519_signature, mldsa_signature) = parse_hybrid_signature(signature)?;
    let preimage = hybrid_signing_preimage(domain, message);

    verifying_key
        .ed25519
        .verify_strict(&preimage, &ed25519_signature)
        .map_err(|err| {
            PqSignError::validation(format!("ed25519 component verification failed: {err}"))
        })?;
    verifying_key
        .mldsa
        .verify(&preimage, &mldsa_signature)
        .map_err(|err| {
            PqSignError::validation(format!("ML-DSA-65 component verification failed: {err}"))
        })?;
    Ok(())
}

fn decode_fixed<const N: usize>(encoded: &str, label: &str) -> Result<[u8; N]> {
    let bytes = hex::decode(encoded)
        .map_err(|err| PqSignError::validation(format!("invalid hex for {label}: {err}")))?;
    bytes.try_into().map_err(|_| {
        PqSignError::validation(format!("invalid {label} length: expected {N} bytes"))
    })
}

/// SLH-DSA signing key. Checkpoint anchors use the SHA2-128s parameter set: the
/// most conservative hash-based option, and its small public key keeps the
/// anchor entries compact.
pub struct SlhDsaSigningKey {
    key: SlhDsaKey<SlhDsaParams>,
    seed: Zeroizing<[u8; SLH_DSA_KEYGEN_SEED_BYTES]>,
}

#[derive(Clone)]
pub struct SlhDsaVerifyingKey {
    key: SlhDsaVerifyingKeyInner<SlhDsaParams>,
}

impl SlhDsaSigningKey {
    pub fn generate() -> Self {
        let mut seed = [0u8; SLH_DSA_KEYGEN_SEED_BYTES];
        fill_random(&mut seed);
        Self::from_seed_bytes(&seed)
    }

    pub fn from_seed_hex(seed_hex: &str) -> Result<Self> {
        let seed = decode_fixed::<SLH_DSA_KEYGEN_SEED_BYTES>(seed_hex, "SLH-DSA seed")?;
        Ok(Self::from_seed_bytes(&seed))
    }

    fn from_seed_bytes(seed: &[u8; SLH_DSA_KEYGEN_SEED_BYTES]) -> Self {
        let (sk_seed, rest) = seed.split_at(SLH_DSA_SEED_BYTES);
        let (sk_prf, pk_seed) = rest.split_at(SLH_DSA_SEED_BYTES);
        Self {
            key: SlhDsaKey::slh_keygen_internal(sk_seed, sk_prf, pk_seed),
            seed: Zeroizing::new(*seed),
        }
    }

    pub fn seed_hex(&self) -> String {
        hex::encode(self.seed.as_slice())
    }

    pub fn verifying_key(&self) -> SlhDsaVerifyingKey {
        SlhDsaVerifyingKey {
            key: self.key.verifying_key(),
        }
    }
}

impl SlhDsaVerifyingKey {
    pub fn from_public_key_hex(public_key_hex: &str) -> Result<Self> {
        let bytes =
            decode_fixed::<SLH_DSA_PUBLIC_KEY_BYTES>(public_key_hex, "SLH-DSA public key")?;
        let key = SlhDsaVerifyingKeyInner::try_from(bytes.as_slice())
            .map_err(|err| PqSignError::validation(format!("invalid SLH-DSA public key: {err}")))?;
        Ok(Self { key })
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(self.key.to_bytes().as_slice())
    }
}

/// Signing preimage for any labelled scheme: `domain || 0x00 || label || 0x00 || message`.
pub fn scheme_signing_preimage(domain: &str, label: &str, message: &[u8]) -> Vec<u8> {
    let mut preimage = Vec::with_capacity(domain.len() + label.len() + message.len() + 2);
    preimage.extend_from_slice(domain.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(label.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(message);
    preimage
}

pub fn sign_slhdsa(key: &SlhDsaSigningKey, domain: &str, message: &[u8]) -> String {
    let preimage = scheme_signing_preimage(domain, SLH_DSA_SIGNATURE_SCHEME_LABEL, message);
    let signature = key
        .key
        .try_sign(&preimage)
        .expect("SLH-DSA signing is deterministic and cannot fail");
    format!(
        "{SLH_DSA_SIGNATURE_SCHEME_LABEL}:{}",
        hex::encode(signature.to_bytes().as_slice())
    )
}

pub fn verify_slhdsa(
    verifying_key: &SlhDsaVerifyingKey,
    domain: &str,
    message: &[u8],
    signature: &str,
) -> Result<()> {
    let prefix = format!("{SLH_DSA_SIGNATURE_SCHEME_LABEL}:");
    let payload = signature
        .strip_prefix(&prefix)
        .ok_or_else(|| PqSignError::validation("missing SLH-DSA scheme label"))?;
    let bytes = hex::decode(payload)
        .map_err(|err| PqSignError::validation(format!("invalid SLH-DSA signature hex: {err}")))?;
    if bytes.len() != SLH_DSA_SIGNATURE_BYTES {
        return Err(PqSignError::validation(format!(
            "invalid SLH-DSA signature length: expected {SLH_DSA_SIGNATURE_BYTES} bytes, got {}",
            bytes.len()
        )));
    }
    let signature = SlhDsaSignature::try_from(bytes.as_slice())
        .map_err(|err| PqSignError::validation(format!("invalid SLH-DSA signature: {err}")))?;
    let preimage = scheme_signing_preimage(domain, SLH_DSA_SIGNATURE_SCHEME_LABEL, message);
    verifying_key
        .key
        .verify(&preimage, &signature)
        .map_err(|err| PqSignError::validation(format!("SLH-DSA verification failed: {err}")))
}

/// SLH-DSA-128s checkpoint anchors commit to a height and block hash. History is
/// never rewritten; the anchor only adds an independent, hash-based witness.
pub fn checkpoint_anchor_message(height: u64, block_hash: &str) -> String {
    serde_json::json!({
        "block_hash": block_hash,
        "height": height,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519_SEED: &str = "3131313131313131313131313131313131313131313131313131313131313131";
    const MLDSA_SEED: &str = "4141414141414141414141414141414141414141414141414141414141414141";
    const VECTOR_MESSAGE: &str = "citizen-hybrid-sig-vector-1";

    fn fixed_key() -> HybridSigningKey {
        HybridSigningKey::from_seeds(ED25519_SEED, MLDSA_SEED).expect("fixed key")
    }

    #[test]
    fn sign_and_verify_round_trip() {
        let key = fixed_key();
        let verifying_key = key.verifying_key();
        let signature = sign_hybrid(&key, HYBRID_SIGNATURE_DOMAIN, b"round trip message");
        assert!(signature.starts_with(HYBRID_SIGNATURE_SCHEME_LABEL));
        assert_eq!(
            signature.len(),
            HYBRID_SIGNATURE_SCHEME_LABEL.len() + 1 + HYBRID_SIGNATURE_BYTES * 2
        );

        verify_hybrid(
            &verifying_key,
            HYBRID_SIGNATURE_DOMAIN,
            b"round trip message",
            &signature,
        )
        .expect("signature verifies");
    }

    #[test]
    fn rejects_tampered_message_signature_and_domain() {
        let key = fixed_key();
        let verifying_key = key.verifying_key();
        let signature = sign_hybrid(&key, HYBRID_SIGNATURE_DOMAIN, b"original message");

        assert!(verify_hybrid(&verifying_key, HYBRID_SIGNATURE_DOMAIN, b"tampered", &signature)
            .is_err());
        assert!(verify_hybrid(&verifying_key, "other.domain", b"original message", &signature)
            .is_err());

        let mut bytes = hex::decode(signature.split_once(':').expect("label").1).expect("hex");
        bytes[0] ^= 0x01;
        let tampered = format!(
            "{HYBRID_SIGNATURE_SCHEME_LABEL}:{}",
            hex::encode(bytes)
        );
        assert!(verify_hybrid(
            &verifying_key,
            HYBRID_SIGNATURE_DOMAIN,
            b"original message",
            &tampered
        )
        .is_err());
    }

    #[test]
    fn rejects_stripped_or_foreign_signature_components() {
        let key = fixed_key();
        let verifying_key = key.verifying_key();
        let signature = sign_hybrid(&key, HYBRID_SIGNATURE_DOMAIN, b"component stripping");
        let bytes = hex::decode(signature.split_once(':').expect("label").1).expect("hex");

        let stripped_ed25519_only = format!(
            "{HYBRID_SIGNATURE_SCHEME_LABEL}:{}",
            hex::encode(&bytes[..ED25519_SIGNATURE_BYTES])
        );
        assert!(verify_hybrid(
            &verifying_key,
            HYBRID_SIGNATURE_DOMAIN,
            b"component stripping",
            &stripped_ed25519_only
        )
        .is_err());

        let mut zeroed_mldsa = bytes.clone();
        zeroed_mldsa[ED25519_SIGNATURE_BYTES..].fill(0);
        let zeroed = format!(
            "{HYBRID_SIGNATURE_SCHEME_LABEL}:{}",
            hex::encode(zeroed_mldsa)
        );
        assert!(verify_hybrid(
            &verifying_key,
            HYBRID_SIGNATURE_DOMAIN,
            b"component stripping",
            &zeroed
        )
        .is_err());

        let foreign_label = format!("ed25519:{}", hex::encode(bytes));
        assert!(verify_hybrid(
            &verifying_key,
            HYBRID_SIGNATURE_DOMAIN,
            b"component stripping",
            &foreign_label
        )
        .is_err());
    }

    #[test]
    fn rejects_wrong_verifying_key() {
        let key = fixed_key();
        let other_key =
            HybridSigningKey::from_seeds(&"32".repeat(32), &"42".repeat(32)).expect("other key");
        let signature = sign_hybrid(&key, HYBRID_SIGNATURE_DOMAIN, b"wrong key");
        assert!(verify_hybrid(
            &other_key.verifying_key(),
            HYBRID_SIGNATURE_DOMAIN,
            b"wrong key",
            &signature
        )
        .is_err());
    }

    #[test]
    fn consensus_message_builders_are_canonical() {
        assert_eq!(
            prevote_signing_message(42, "sha256:abc", "validator-alpha"),
            "{\"block_hash\":\"sha256:abc\",\"height\":42,\"validator_id\":\"validator-alpha\"}"
        );
        assert_eq!(
            commit_proof_signing_message(42, "sha256:abc"),
            "{\"block_hash\":\"sha256:abc\",\"height\":42}"
        );
    }

    #[test]
    fn hybrid_signatures_cover_consensus_domains() {
        let key = fixed_key();
        let verifying_key = key.verifying_key();

        let prevote = prevote_signing_message(7, "sha256:block", "validator-a");
        let prevote_signature = sign_hybrid(&key, PREVOTE_SIGNING_DOMAIN, prevote.as_bytes());
        verify_hybrid(
            &verifying_key,
            PREVOTE_SIGNING_DOMAIN,
            prevote.as_bytes(),
            &prevote_signature,
        )
        .expect("prevote signature verifies");
        assert!(
            verify_hybrid(
                &verifying_key,
                COMMIT_PROOF_SIGNING_DOMAIN,
                prevote.as_bytes(),
                &prevote_signature
            )
            .is_err(),
            "prevote signatures must not verify as commit proofs"
        );

        let commit = commit_proof_signing_message(7, "sha256:block");
        let commit_signature =
            sign_hybrid(&key, COMMIT_PROOF_SIGNING_DOMAIN, commit.as_bytes());
        verify_hybrid(
            &verifying_key,
            COMMIT_PROOF_SIGNING_DOMAIN,
            commit.as_bytes(),
            &commit_signature,
        )
        .expect("commit proof signature verifies");
    }

    #[test]
    fn did_round_trips() {
        let key = fixed_key();
        let verifying_key = key.verifying_key();
        let did = verifying_key.to_did();
        assert!(did.starts_with("did:key:hybrid-ed25519-mldsa65:"));
        let restored = HybridVerifyingKey::from_did(&did).expect("did parses");
        assert_eq!(restored.public_key_hex(), verifying_key.public_key_hex());
        assert!(HybridVerifyingKey::from_did("did:key:ed25519:0011").is_err());
        assert!(HybridVerifyingKey::from_public_key_hex("0011").is_err());
    }

    #[test]
    fn seed_export_round_trips() {
        let key = fixed_key();
        let restored =
            HybridSigningKey::from_seeds(&key.ed25519_seed_hex(), &key.mldsa_seed_hex())
                .expect("restore");
        assert_eq!(
            restored.verifying_key().public_key_hex(),
            key.verifying_key().public_key_hex()
        );
        assert_eq!(key.ed25519_seed_hex(), ED25519_SEED);
        assert_eq!(key.mldsa_seed_hex(), MLDSA_SEED);
    }

    #[test]
    fn signature_matches_shared_vector() {
        let document: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/test-vectors/pq/sig_hybrid.json"
        ))
        .expect("valid hybrid signature vectors");
        let vector = &document["vectors"][0];

        let key = HybridSigningKey::from_seeds(
            vector["ed25519_seed_hex"].as_str().expect("ed25519 seed"),
            vector["mldsa_seed_hex"].as_str().expect("mldsa seed"),
        )
        .expect("vector key");
        let verifying_key = key.verifying_key();

        assert_eq!(
            verifying_key.ed25519_public_key_hex(),
            vector["expected_ed25519_public_key_hex"]
                .as_str()
                .expect("ed25519 public")
        );
        assert_eq!(
            verifying_key.mldsa_public_key_hex(),
            vector["expected_mldsa_public_key_hex"]
                .as_str()
                .expect("mldsa public")
        );
        assert_eq!(
            verifying_key.to_did(),
            vector["expected_did"].as_str().expect("did")
        );

        let domain = document["domain"].as_str().expect("domain");
        let signature = sign_hybrid(
            &key,
            domain,
            vector["message_utf8"].as_str().expect("message").as_bytes(),
        );
        assert_eq!(
            signature,
            vector["expected_signature"].as_str().expect("signature")
        );
        verify_hybrid(
            &verifying_key,
            domain,
            vector["message_utf8"].as_str().expect("message").as_bytes(),
            &signature,
        )
        .expect("vector signature verifies");
    }

    fn slhdsa_test_key(seed: u8) -> SlhDsaSigningKey {
        SlhDsaSigningKey::from_seed_hex(&hex::encode([seed; SLH_DSA_KEYGEN_SEED_BYTES]))
            .expect("slh-dsa key")
    }

    #[test]
    fn slhdsa_keypair_is_deterministic_for_a_seed() {
        let a = slhdsa_test_key(7);
        let b = slhdsa_test_key(7);
        assert_eq!(a.seed_hex(), b.seed_hex());
        assert_eq!(
            a.verifying_key().public_key_hex(),
            b.verifying_key().public_key_hex()
        );
        assert_eq!(
            a.verifying_key().public_key_hex().len(),
            SLH_DSA_PUBLIC_KEY_BYTES * 2
        );
    }

    #[test]
    fn slhdsa_checkpoint_anchor_round_trips() {
        let key = slhdsa_test_key(9);
        let verifying_key = key.verifying_key();
        let message = checkpoint_anchor_message(42, "block-hash-42");

        let signature = sign_slhdsa(&key, SLH_DSA_SIGNING_DOMAIN, message.as_bytes());
        assert!(signature.starts_with(SLH_DSA_SIGNATURE_SCHEME_LABEL));
        assert_eq!(
            signature.len(),
            SLH_DSA_SIGNATURE_SCHEME_LABEL.len() + 1 + SLH_DSA_SIGNATURE_BYTES * 2
        );
        verify_slhdsa(
            &verifying_key,
            SLH_DSA_SIGNING_DOMAIN,
            message.as_bytes(),
            &signature,
        )
        .expect("checkpoint anchor verifies");
    }

    #[test]
    fn slhdsa_rejects_tampering_and_wrong_domains() {
        let key = slhdsa_test_key(11);
        let verifying_key = key.verifying_key();
        let message = checkpoint_anchor_message(7, "block-hash-7");
        let signature = sign_slhdsa(&key, SLH_DSA_SIGNING_DOMAIN, message.as_bytes());

        assert!(verify_slhdsa(
            &verifying_key,
            COMMIT_PROOF_SIGNING_DOMAIN,
            message.as_bytes(),
            &signature
        )
        .is_err());

        assert!(verify_slhdsa(
            &verifying_key,
            SLH_DSA_SIGNING_DOMAIN,
            checkpoint_anchor_message(8, "block-hash-7").as_bytes(),
            &signature
        )
        .is_err());

        let mut tampered = signature.clone();
        let replacement = if tampered.ends_with('a') { "b" } else { "a" };
        tampered.pop();
        tampered.push_str(replacement);
        assert!(verify_slhdsa(
            &verifying_key,
            SLH_DSA_SIGNING_DOMAIN,
            message.as_bytes(),
            &tampered
        )
        .is_err());

        let relabelled =
            signature.replacen(SLH_DSA_SIGNATURE_SCHEME_LABEL, HYBRID_SIGNATURE_SCHEME_LABEL, 1);
        assert!(verify_slhdsa(
            &verifying_key,
            SLH_DSA_SIGNING_DOMAIN,
            message.as_bytes(),
            &relabelled
        )
        .is_err());
    }
}
