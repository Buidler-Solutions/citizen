use citizen_pqsign::{
    verify_hybrid, HybridVerifyingKey, COMMIT_PROOF_SIGNING_DOMAIN,
};
use citizen_types::{
    Block, BlockHeader, CommitProof, GovernanceVote, LedgerEntry, ProtocolError, ValidatorId,
};
use ed25519_dalek::{
    Signature, Signer, SigningKey, VerifyingKey, PUBLIC_KEY_LENGTH, SECRET_KEY_LENGTH,
};
use parking_lot::RwLock;
use rand_core::OsRng as DalekOsRng;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, ProtocolError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureScheme {
    Ed25519,
    HybridEd25519MlDsa65,
    SlhDsa128s,
}

impl SignatureScheme {
    pub fn as_label(&self) -> &'static str {
        match self {
            SignatureScheme::Ed25519 => "ed25519",
            SignatureScheme::HybridEd25519MlDsa65 => "hybrid-ed25519-mldsa65",
            SignatureScheme::SlhDsa128s => "slhdsa-128s",
        }
    }

    pub fn parse_label(label: &str) -> Result<Self> {
        match label {
            "ed25519" => Ok(SignatureScheme::Ed25519),
            "hybrid-ed25519-mldsa65" => Ok(SignatureScheme::HybridEd25519MlDsa65),
            "slhdsa-128s" => Ok(SignatureScheme::SlhDsa128s),
            other => Err(ProtocolError::crypto(format!(
                "unsupported signature scheme label: {other}"
            ))),
        }
    }

    pub fn is_post_quantum(&self) -> bool {
        matches!(
            self,
            SignatureScheme::HybridEd25519MlDsa65 | SignatureScheme::SlhDsa128s
        )
    }
}

pub fn split_signature_scheme(signature: &str) -> Result<(SignatureScheme, &str)> {
    match signature.split_once(':') {
        Some((label, payload)) => {
            let scheme = SignatureScheme::parse_label(label)?;
            if payload.is_empty() {
                return Err(ProtocolError::crypto(
                    "signature payload is empty after scheme label",
                ));
            }
            Ok((scheme, payload))
        }
        None => Ok((SignatureScheme::Ed25519, signature)),
    }
}

pub fn parse_verifying_key_for_scheme(
    scheme: SignatureScheme,
    encoded: &str,
) -> Result<VerifyingKey> {
    match scheme {
        SignatureScheme::Ed25519 => parse_verifying_key(encoded),
        SignatureScheme::HybridEd25519MlDsa65 | SignatureScheme::SlhDsa128s => {
            Err(ProtocolError::crypto(format!(
                "verifying key parsing for scheme {} is not implemented yet",
                scheme.as_label()
            )))
        }
    }
}

pub fn parse_signature_for_scheme(scheme: SignatureScheme, payload: &str) -> Result<Signature> {
    match scheme {
        SignatureScheme::Ed25519 => {
            let signature_bytes = hex::decode(payload).map_err(|err| {
                ProtocolError::crypto(format!("invalid signature hex: {err}"))
            })?;
            Signature::from_slice(&signature_bytes).map_err(|err| {
                ProtocolError::crypto(format!("invalid signature bytes: {err}"))
            })
        }
        SignatureScheme::HybridEd25519MlDsa65 | SignatureScheme::SlhDsa128s => {
            Err(ProtocolError::crypto(format!(
                "signature parsing for scheme {} is not implemented yet",
                scheme.as_label()
            )))
        }
    }
}

#[derive(Clone)]
pub struct ValidatorKeypair {
    pub validator_id: ValidatorId,
    signing_key: Arc<SigningKey>,
    verifying_key: VerifyingKey,
}

impl ValidatorKeypair {
    pub fn generate(validator_id: ValidatorId) -> Self {
        let mut rng = DalekOsRng;
        let signing_key = SigningKey::generate(&mut rng);
        let verifying_key = signing_key.verifying_key();
        Self {
            validator_id,
            signing_key: Arc::new(signing_key),
            verifying_key,
        }
    }

    pub fn from_secret_bytes(validator_id: ValidatorId, secret: &[u8]) -> Result<Self> {
        if secret.len() != SECRET_KEY_LENGTH {
            return Err(ProtocolError::crypto(format!(
                "invalid secret key length: expected {SECRET_KEY_LENGTH} bytes, got {}",
                secret.len()
            )));
        }
        let mut key_bytes = [0u8; SECRET_KEY_LENGTH];
        key_bytes.copy_from_slice(secret);
        let signing_key = SigningKey::from_bytes(&key_bytes);
        let verifying_key = signing_key.verifying_key();
        Ok(Self {
            validator_id,
            signing_key: Arc::new(signing_key),
            verifying_key,
        })
    }

    pub fn signing_key(&self) -> Arc<SigningKey> {
        self.signing_key.clone()
    }

    pub fn verifying_key(&self) -> &VerifyingKey {
        &self.verifying_key
    }
}

#[derive(Clone, Default)]
pub struct KeyRegistry {
    inner: Arc<RwLock<BTreeMap<ValidatorId, VerifyingKey>>>,
    hybrid_inner: Arc<RwLock<BTreeMap<ValidatorId, HybridVerifyingKey>>>,
}

impl KeyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, validator_id: ValidatorId, key: VerifyingKey) {
        self.inner.write().insert(validator_id, key);
    }

    pub fn get(&self, validator_id: &ValidatorId) -> Option<VerifyingKey> {
        self.inner.read().get(validator_id).copied()
    }

    pub fn insert_hybrid(&self, validator_id: ValidatorId, key: HybridVerifyingKey) {
        self.hybrid_inner.write().insert(validator_id, key);
    }

    pub fn get_hybrid(&self, validator_id: &ValidatorId) -> Option<HybridVerifyingKey> {
        self.hybrid_inner.read().get(validator_id).cloned()
    }
}

pub fn sign_message(keypair: &ValidatorKeypair, message: &[u8]) -> Signature {
    keypair.signing_key.sign(message)
}

pub fn verify_signature(key: &VerifyingKey, message: &[u8], signature: &Signature) -> bool {
    key.verify_strict(message, signature).is_ok()
}

pub fn hash_block_header(header: &BlockHeader) -> String {
    // Serialize header minimally to hash-critical fields.
    // Commit proofs are excluded so the hash remains stable before and after aggregation.
    let mut hasher = Sha256::new();
    hasher.update(header.height.to_be_bytes());
    hasher.update(header.prev_hash.as_bytes());
    hasher.update(header.entry_root.as_bytes());
    hasher.update(header.proposer.as_bytes());
    hasher.update(header.timestamp.to_be_bytes());
    hex::encode(hasher.finalize())
}

pub fn hash_entry(entry: &LedgerEntry) -> String {
    let mut hasher = Sha256::new();
    hasher.update(entry.entry_id.as_bytes());
    hasher.update(entry.namespace.as_bytes());
    hasher.update(entry.action.as_bytes());
    hasher.update(entry.object_id.as_bytes());
    hasher.update(entry.author.as_bytes());
    hasher.update(entry.signature.as_bytes());
    hasher.update(entry.timestamp.to_be_bytes());
    hasher.update(entry.payload.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let encoded_entries: Vec<String> = keys
                .iter()
                .map(|key| {
                    let encoded_key =
                        serde_json::to_string(key).expect("canonical object key serialization");
                    let encoded_value = canonical_json(&map[*key]);
                    format!("{encoded_key}:{encoded_value}")
                })
                .collect();
            format!("{{{}}}", encoded_entries.join(","))
        }
        Value::Array(items) => {
            let encoded_items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", encoded_items.join(","))
        }
        _ => serde_json::to_string(value).expect("canonical scalar serialization"),
    }
}

pub const ENTRY_SIGNING_DOMAIN_V2: &str = "citizen.entry.v2";

pub fn entry_signing_message(entry: &LedgerEntry) -> String {
    canonical_json(&serde_json::json!({
        "entry_id": entry.entry_id,
        "namespace": entry.namespace,
        "action": entry.action,
        "object_id": entry.object_id,
        "payload": entry.payload,
        "author": entry.author,
        "timestamp": entry.timestamp,
    }))
}

pub const VOTE_SIGNING_DOMAIN_V2: &str = "citizen.vote.v1";

pub fn governance_vote_message(vote: &GovernanceVote) -> String {
    canonical_json(&serde_json::json!({
        "proposal_id": vote.proposal_id,
        "validator": vote.validator,
        "vote": vote.vote,
        "cast_at": vote.cast_at,
    }))
}

pub fn canonical_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let normalized = serde_json::to_value(value).map_err(|err| {
        ProtocolError::crypto(format!("failed to serialize canonical value: {err}"))
    })?;
    Ok(canonical_json(&normalized).into_bytes())
}

pub fn compute_entry_weight(entry: &LedgerEntry) -> Result<u64> {
    let canonical = canonical_json_bytes(entry)?;
    Ok(canonical.len() as u64)
}

pub fn compute_block_weight(block: &Block) -> Result<u64> {
    let canonical = canonical_json_bytes(block)?;
    Ok(canonical.len() as u64)
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

pub fn aggregate_signatures(
    signatures: &BTreeMap<ValidatorId, Signature>,
    quorum: usize,
) -> Result<CommitProof> {
    if signatures.len() < quorum {
        return Err(ProtocolError::crypto("insufficient signatures for quorum"));
    }
    Ok(CommitProof {
        aggregated_signature: encode_signatures(signatures),
        participant_ids: signatures.keys().cloned().collect(),
        proof_scheme: None,
    })
}

fn encode_signatures(signatures: &BTreeMap<ValidatorId, Signature>) -> String {
    signatures
        .iter()
        .map(|(id, sig)| format!("{id}:{:x}", sig))
        .collect::<Vec<_>>()
        .join("|")
}

pub fn verify_commit_proof(
    registry: &KeyRegistry,
    header: &BlockHeader,
    proof: &CommitProof,
) -> Result<()> {
    // The genesis block is created unilaterally by the node that initialises the
    // chain, so there is no validator set to sign it. Every other block must be
    // backed by real signatures from admitted validators; there is no shortcut.
    if header.height == 0 {
        return Ok(());
    }
    if proof.aggregated_signature.trim().is_empty() || proof.participant_ids.is_empty() {
        return Err(ProtocolError::ConsensusViolation(format!(
            "block at height {} carries no commit proof",
            header.height
        )));
    }
    let message = hash_block_header(header);
    match proof.proof_scheme.as_deref() {
        None | Some("ed25519") => {
            verify_ed25519_commit_proof(registry, header, proof, &message)?;
        }
        Some(scheme_label) => {
            let scheme = SignatureScheme::parse_label(scheme_label)?;
            match scheme {
                SignatureScheme::Ed25519 => {
                    verify_ed25519_commit_proof(registry, header, proof, &message)?;
                }
                SignatureScheme::HybridEd25519MlDsa65 => {
                    verify_hybrid_commit_proof(registry, header, proof)?;
                }
                SignatureScheme::SlhDsa128s => {
                    return Err(ProtocolError::ConsensusViolation(format!(
                        "commit proof scheme {} is not supported yet",
                        scheme.as_label()
                    )));
                }
            }
        }
    }
    Ok(())
}

fn verify_ed25519_commit_proof(
    registry: &KeyRegistry,
    header: &BlockHeader,
    proof: &CommitProof,
    message: &str,
) -> Result<()> {
    let signature_pairs = decode_signatures(&proof.aggregated_signature)?;
    if signature_pairs.is_empty() {
        return Err(ProtocolError::ConsensusViolation(format!(
            "block at height {} carries an empty commit proof",
            header.height
        )));
    }
    if signature_pairs.len() != proof.participant_ids.len() {
        return Err(ProtocolError::crypto("signature participant set mismatch"));
    }
    for (validator_id, signature) in signature_pairs {
        let key = registry
            .get(&validator_id)
            .ok_or_else(|| ProtocolError::MissingValidator(validator_id.clone()))?;
        if !verify_signature(&key, message.as_bytes(), &signature) {
            return Err(ProtocolError::crypto(format!(
                "invalid signature from {validator_id}"
            )));
        }
    }
    Ok(())
}

fn verify_hybrid_commit_proof(
    registry: &KeyRegistry,
    header: &BlockHeader,
    proof: &CommitProof,
) -> Result<()> {
    let segments: Vec<&str> = proof
        .aggregated_signature
        .split('|')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Err(ProtocolError::ConsensusViolation(format!(
            "block at height {} carries an empty commit proof",
            header.height
        )));
    }
    if segments.len() != proof.participant_ids.len() {
        return Err(ProtocolError::crypto("signature participant set mismatch"));
    }

    let message = citizen_pqsign::commit_proof_signing_message(
        header.height,
        &hash_block_header(header),
    );
    for segment in segments {
        let (validator_id, signature_wire) = segment.split_once(':').ok_or_else(|| {
            ProtocolError::crypto("hybrid commit proof segment is missing its validator id")
        })?;
        let validator_id = validator_id.to_string();
        let key = registry
            .get_hybrid(&validator_id)
            .ok_or_else(|| ProtocolError::MissingValidator(validator_id.clone()))?;
        verify_hybrid(
            &key,
            COMMIT_PROOF_SIGNING_DOMAIN,
            message.as_bytes(),
            signature_wire,
        )
        .map_err(|err| {
            ProtocolError::crypto(format!("invalid hybrid signature from {validator_id}: {err}"))
        })?;
    }
    Ok(())
}

fn decode_signatures(encoded: &str) -> Result<Vec<(ValidatorId, Signature)>> {
    encoded
        .split('|')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let (validator, sig_hex) = segment
                .split_once(':')
                .ok_or_else(|| ProtocolError::crypto("malformed signature encoding"))?;
            let bytes = hex::decode(sig_hex)
                .map_err(|err| ProtocolError::crypto(format!("invalid signature hex: {err}")))?;
            let signature = Signature::from_slice(&bytes)
                .map_err(|err| ProtocolError::crypto(format!("invalid signature bytes: {err}")))?;
            Ok((validator.to_string(), signature))
        })
        .collect()
}

pub fn quorum_threshold(total_validators: usize, quorum_bps: u32) -> usize {
    let numerator = total_validators * quorum_bps as usize;
    (numerator + 9_999) / 10_000
}

pub fn parse_verifying_key(encoded: &str) -> Result<VerifyingKey> {
    let bytes = hex::decode(encoded)
        .map_err(|err| ProtocolError::crypto(format!("invalid verifying key hex: {err}")))?;
    if bytes.len() != PUBLIC_KEY_LENGTH {
        return Err(ProtocolError::crypto(format!(
            "invalid verifying key length: expected {PUBLIC_KEY_LENGTH} bytes, got {}",
            bytes.len()
        )));
    }
    let mut key_bytes = [0u8; PUBLIC_KEY_LENGTH];
    key_bytes.copy_from_slice(&bytes);
    VerifyingKey::from_bytes(&key_bytes)
        .map_err(|err| ProtocolError::crypto(format!("invalid verifying key bytes: {err}")))
}

pub fn verifying_key_to_string(key: &VerifyingKey) -> String {
    hex::encode(key.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use citizen_types::{Block, LedgerEntry};
    use serde::Deserialize;
    use std::collections::BTreeSet;

    #[derive(Debug, Deserialize)]
    struct VectorFile {
        vectors: Vec<TestVector>,
    }

    #[derive(Debug, Deserialize)]
    struct TestVector {
        manifest: Option<Value>,
        field_commitment_input: Option<Value>,
        expected_canonical_json: String,
        expected_sha256: String,
    }

    #[test]
    fn quorum_calculation_rounds_up() {
        assert_eq!(quorum_threshold(5, 6667), 4);
        assert_eq!(quorum_threshold(10, 6667), 7);
    }

    #[test]
    fn quorum_matches_bft_threshold_at_every_size() {
        // With 6667 bps the threshold is exactly N - f where f = floor((N-1)/3),
        // i.e. the classic "tolerate f Byzantine validators" quorum. It must hold
        // for a single-node chain as well as a large federation.
        for total in 1..=40usize {
            let f = (total - 1) / 3;
            let expected = total - f;
            assert_eq!(
                quorum_threshold(total, 6667),
                expected,
                "quorum mismatch for {total} validators"
            );
        }

        assert_eq!(quorum_threshold(1, 6667), 1);
        assert_eq!(quorum_threshold(2, 6667), 2);
        assert_eq!(quorum_threshold(3, 6667), 3);
        assert_eq!(quorum_threshold(4, 6667), 3);
        assert_eq!(quorum_threshold(6, 6667), 5);
        assert_eq!(quorum_threshold(30, 6667), 21);
    }

    #[test]
    fn quorum_never_exceeds_the_validator_set() {
        for total in 0..=20usize {
            for bps in [5001u32, 6667, 9000, 10_000] {
                let quorum = quorum_threshold(total, bps);
                assert!(
                    quorum <= total,
                    "quorum {quorum} exceeds validator count {total} at {bps} bps"
                );
            }
        }
    }

    fn hybrid_test_header() -> BlockHeader {
        BlockHeader {
            height: 7,
            prev_hash: "sha256:prev".to_string(),
            entry_root: "sha256:root".to_string(),
            proposer: "validator-a".to_string(),
            timestamp: 1_736_500_000,
            commit_proof: CommitProof {
                aggregated_signature: String::new(),
                participant_ids: BTreeSet::new(),
                proof_scheme: None,
            },
        }
    }

    fn hybrid_validator(id: &str, ed25519_seed: u8, mldsa_seed: u8) -> (String, citizen_pqsign::HybridSigningKey) {
        let key = citizen_pqsign::HybridSigningKey::from_seeds(
            &hex::encode([ed25519_seed; 32]),
            &hex::encode([mldsa_seed; 32]),
        )
        .expect("hybrid validator key");
        (id.to_string(), key)
    }

    #[test]
    fn hybrid_commit_proof_verifies() {
        let header = hybrid_test_header();
        let message = citizen_pqsign::commit_proof_signing_message(
            header.height,
            &hash_block_header(&header),
        );
        let registry = KeyRegistry::new();
        let mut segments = Vec::new();
        let mut participants = BTreeSet::new();

        for (id, key) in [
            hybrid_validator("validator-a", 0x21, 0x22),
            hybrid_validator("validator-b", 0x23, 0x24),
        ] {
            registry.insert_hybrid(id.clone(), key.verifying_key());
            let signature = citizen_pqsign::sign_hybrid(
                &key,
                citizen_pqsign::COMMIT_PROOF_SIGNING_DOMAIN,
                message.as_bytes(),
            );
            segments.push(format!("{id}:{signature}"));
            participants.insert(id);
        }

        let proof = CommitProof {
            aggregated_signature: segments.join("|"),
            participant_ids: participants,
            proof_scheme: Some(citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL.to_string()),
        };

        verify_commit_proof(&registry, &header, &proof).expect("hybrid commit proof verifies");
    }

    #[test]
    fn hybrid_commit_proof_rejects_tampering_and_missing_keys() {
        let header = hybrid_test_header();
        let message = citizen_pqsign::commit_proof_signing_message(
            header.height,
            &hash_block_header(&header),
        );
        let registry = KeyRegistry::new();
        let (id, key) = hybrid_validator("validator-a", 0x31, 0x32);
        registry.insert_hybrid(id.clone(), key.verifying_key());
        let signature = citizen_pqsign::sign_hybrid(
            &key,
            citizen_pqsign::COMMIT_PROOF_SIGNING_DOMAIN,
            message.as_bytes(),
        );

        let mut tampered = signature.clone();
        tampered.push('0');
        let tampered_proof = CommitProof {
            aggregated_signature: format!("{id}:{tampered}"),
            participant_ids: BTreeSet::from([id.clone()]),
            proof_scheme: Some(citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL.to_string()),
        };
        assert!(verify_commit_proof(&registry, &header, &tampered_proof).is_err());

        let unknown_validator = CommitProof {
            aggregated_signature: format!("validator-z:{signature}"),
            participant_ids: BTreeSet::from(["validator-z".to_string()]),
            proof_scheme: Some(citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL.to_string()),
        };
        assert!(matches!(
            verify_commit_proof(&registry, &header, &unknown_validator),
            Err(ProtocolError::MissingValidator(_))
        ));

        let unknown_scheme = CommitProof {
            aggregated_signature: format!("{id}:{signature}"),
            participant_ids: BTreeSet::from([id]),
            proof_scheme: Some("rsa-3072".to_string()),
        };
        assert!(verify_commit_proof(&registry, &header, &unknown_scheme).is_err());
    }

    #[test]
    fn hybrid_commit_proof_rejects_wrong_domain_signature() {
        let header = hybrid_test_header();
        let registry = KeyRegistry::new();
        let (id, key) = hybrid_validator("validator-a", 0x41, 0x42);
        registry.insert_hybrid(id.clone(), key.verifying_key());
        let wrong_domain_signature = citizen_pqsign::sign_hybrid(
            &key,
            citizen_pqsign::PREVOTE_SIGNING_DOMAIN,
            b"not a commit proof",
        );
        let proof = CommitProof {
            aggregated_signature: format!("{id}:{wrong_domain_signature}"),
            participant_ids: BTreeSet::from([id]),
            proof_scheme: Some(citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL.to_string()),
        };
        assert!(verify_commit_proof(&registry, &header, &proof).is_err());
    }

    #[test]
    fn file_commitment_vectors_match_canonical_hashes() {
        let vectors: VectorFile = serde_json::from_str(include_str!(
            "../../../docs/test-vectors/file_commitment_test_vectors.json"
        ))
        .expect("valid file commitment vectors");

        for vector in vectors.vectors {
            let input = vector.manifest.expect("manifest vector input");
            let canonical = canonical_json(&input);
            assert_eq!(canonical, vector.expected_canonical_json);
            assert_eq!(sha256_hex(&canonical), vector.expected_sha256);
        }
    }

    #[test]
    fn payload_field_commitment_vectors_match_canonical_hashes() {
        let vectors: VectorFile = serde_json::from_str(include_str!(
            "../../../docs/test-vectors/payload_field_commitment_test_vectors.json"
        ))
        .expect("valid payload commitment vectors");

        for vector in vectors.vectors {
            let input = vector
                .field_commitment_input
                .expect("field commitment vector input");
            let canonical = canonical_json(&input);
            assert_eq!(canonical, vector.expected_canonical_json);
            assert_eq!(sha256_hex(&canonical), vector.expected_sha256);
        }
    }

    #[test]
    fn canonical_json_bytes_matches_string_encoding() {
        let value = serde_json::json!({
            "z": [3, 2, 1],
            "a": { "k": "v", "i": 1 }
        });
        let encoded = canonical_json_bytes(&value).expect("canonical bytes");
        assert_eq!(encoded, canonical_json(&value).into_bytes());
    }

    #[test]
    fn canonical_json_conformance_vectors_match() {
        #[derive(Debug, Deserialize)]
        struct ConformanceVectorFile {
            vectors: Vec<ConformanceVector>,
        }

        #[derive(Debug, Deserialize)]
        struct ConformanceVector {
            id: String,
            input: Value,
            expected_canonical_json: String,
            expected_sha256: String,
        }

        let vectors: ConformanceVectorFile = serde_json::from_str(include_str!(
            "../../../docs/test-vectors/canonical_json_conformance.json"
        ))
        .expect("valid canonical json conformance vectors");

        for vector in vectors.vectors {
            let canonical = canonical_json(&vector.input);
            assert_eq!(
                canonical, vector.expected_canonical_json,
                "canonical mismatch for vector {}",
                vector.id
            );
            assert_eq!(
                sha256_hex(&canonical),
                vector.expected_sha256,
                "sha256 mismatch for vector {}",
                vector.id
            );
        }
    }

    #[test]
    fn compute_weight_fixtures_match_expected_weights() {
        let entry_cases = [
            ("entry_case_baseline", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/entry_case_baseline.json"), 323_u64),
            ("entry_case_empty_payload", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/entry_case_empty_payload.json"), 272_u64),
            ("entry_case_unicode_nested", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/entry_case_unicode_nested.json"), 361_u64),
            ("entry_case_large_payload", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/entry_case_large_payload.json"), 1117_u64),
            ("entry_case_selective_encrypted_fields", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/entry_case_selective_encrypted_fields.json"), 1064_u64),
            ("entry_case_prefixed_signature", include_str!("../../../docs/fixtures/indexer-metrics/weights/v2/entry_case_prefixed_signature.json"), 440_u64),
        ];

        for (fixture_id, fixture, expected_weight_bytes) in entry_cases {
            let entry: LedgerEntry = serde_json::from_str(fixture).expect("entry fixture");
            let first = compute_entry_weight(&entry).expect("entry weight");
            let second = compute_entry_weight(&entry).expect("entry weight rerun");
            assert_eq!(first, second, "entry fixture rerun mismatch: {fixture_id}");
            assert_eq!(
                first, expected_weight_bytes,
                "entry fixture expected mismatch: {fixture_id}"
            );
        }

        let block_cases = [
            ("block_case_empty", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/block_case_empty.json"), 253_u64),
            ("block_case_mixed_entries", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/block_case_mixed_entries.json"), 1004_u64),
            ("block_case_simulation_regression", include_str!("../../../docs/fixtures/indexer-metrics/weights/v1/block_case_simulation_regression.json"), 1295_u64),
        ];

        for (fixture_id, fixture, expected_weight_bytes) in block_cases {
            let block: Block = serde_json::from_str(fixture).expect("block fixture");
            let first = compute_block_weight(&block).expect("block weight");
            let second = compute_block_weight(&block).expect("block weight rerun");
            assert_eq!(first, second, "block fixture rerun mismatch: {fixture_id}");
            assert_eq!(
                first, expected_weight_bytes,
                "block fixture expected mismatch: {fixture_id}"
            );
        }
    }

    #[test]
    fn malformed_weight_fixture_decode_fails_closed() {
        let malformed_fixture = r#"{
            "entry_id": "not-a-uuid",
            "namespace": "identity.citizen",
            "action": "REGISTER",
            "object_id": "did:citizen:broken",
            "payload": {},
            "author": "did:key:author-malformed",
            "signature": "ed25519:signature-malformed",
            "timestamp": 1735690999
        }"#;
        let parsed = serde_json::from_str::<LedgerEntry>(malformed_fixture);
        assert!(parsed.is_err(), "malformed payload should not decode");
    }

    #[test]
    fn signature_scheme_labels_round_trip() {
        for scheme in [
            SignatureScheme::Ed25519,
            SignatureScheme::HybridEd25519MlDsa65,
            SignatureScheme::SlhDsa128s,
        ] {
            assert_eq!(SignatureScheme::parse_label(scheme.as_label()).unwrap(), scheme);
        }
    }

    #[test]
    fn unknown_signature_scheme_label_fails_closed() {
        assert!(SignatureScheme::parse_label("rsa").is_err());
        assert!(SignatureScheme::parse_label("").is_err());
        assert!(SignatureScheme::parse_label("mldsa44").is_err());
    }

    #[test]
    fn split_signature_scheme_bare_hex_defaults_to_ed25519() {
        let bare = "a".repeat(128);
        let (scheme, payload) = split_signature_scheme(&bare).expect("bare hex splits");
        assert_eq!(scheme, SignatureScheme::Ed25519);
        assert_eq!(payload, bare);
    }

    #[test]
    fn split_signature_scheme_reads_label_prefix() {
        let (scheme, payload) = split_signature_scheme("ed25519:0011").expect("ed25519 prefix");
        assert_eq!(scheme, SignatureScheme::Ed25519);
        assert_eq!(payload, "0011");

        let (scheme, payload) =
            split_signature_scheme("hybrid-ed25519-mldsa65:3300").expect("hybrid prefix");
        assert_eq!(scheme, SignatureScheme::HybridEd25519MlDsa65);
        assert_eq!(payload, "3300");
    }

    #[test]
    fn split_signature_scheme_rejects_empty_payload() {
        assert!(split_signature_scheme("ed25519:").is_err());
    }

    #[test]
    fn split_signature_scheme_rejects_unknown_label() {
        assert!(split_signature_scheme("validator-alpha:deadbeef").is_err());
    }

    #[test]
    fn post_quantum_scheme_detection() {
        assert!(!SignatureScheme::Ed25519.is_post_quantum());
        assert!(SignatureScheme::HybridEd25519MlDsa65.is_post_quantum());
        assert!(SignatureScheme::SlhDsa128s.is_post_quantum());
    }

    #[test]
    fn parse_verifying_key_for_scheme_only_supports_ed25519() {
        let keypair = ValidatorKeypair::generate("validator-scheme-test".to_string());
        let encoded = verifying_key_to_string(keypair.verifying_key());
        assert!(parse_verifying_key_for_scheme(SignatureScheme::Ed25519, &encoded).is_ok());

        for scheme in [
            SignatureScheme::HybridEd25519MlDsa65,
            SignatureScheme::SlhDsa128s,
        ] {
            assert!(parse_verifying_key_for_scheme(scheme, &encoded).is_err());
        }
    }

    #[test]
    fn parse_signature_for_scheme_decodes_ed25519_hex() {
        let keypair = ValidatorKeypair::generate("validator-scheme-test".to_string());
        let message = b"scheme-aware signature decoding";
        let signature = sign_message(&keypair, message);
        let encoded = hex::encode(signature.to_bytes());

        let prefixed = format!("ed25519:{encoded}");
        let (scheme, payload) =
            split_signature_scheme(&prefixed).expect("prefixed signature splits");
        let parsed = parse_signature_for_scheme(scheme, payload).expect("ed25519 signature parses");
        assert_eq!(parsed, signature);

        let (scheme, payload) = split_signature_scheme(&encoded).expect("bare hex splits");
        let parsed = parse_signature_for_scheme(scheme, payload).expect("bare signature parses");
        assert_eq!(parsed, signature);
    }

    #[test]
    fn parse_signature_for_scheme_fails_closed_for_post_quantum_schemes() {
        let encoded = "11".repeat(64);
        for scheme in [
            SignatureScheme::HybridEd25519MlDsa65,
            SignatureScheme::SlhDsa128s,
        ] {
            let err = parse_signature_for_scheme(scheme, &encoded)
                .expect_err("post-quantum schemes must fail closed");
            assert!(err.to_string().contains("not implemented yet"));
        }
    }

    #[test]
    fn parse_signature_for_scheme_rejects_malformed_ed25519_hex() {
        assert!(parse_signature_for_scheme(SignatureScheme::Ed25519, "not-hex").is_err());
        assert!(parse_signature_for_scheme(SignatureScheme::Ed25519, "0011").is_err());
    }

    #[test]
    fn entry_signing_message_matches_legacy_field_set() {
        let entry: LedgerEntry = serde_json::from_value(serde_json::json!({
            "entry_id": "00000000-0000-0000-0000-000000000000",
            "namespace": "audit.procurement",
            "action": "RECORD_EVENT",
            "object_id": "LOT-1",
            "payload": {"b": 2, "a": 1},
            "author": "did:key:ed25519:0011",
            "signature": "ed25519:ff",
            "timestamp": 1_736_500_000
        }))
        .expect("entry fixture");

        let expected = canonical_json(&serde_json::json!({
            "entry_id": entry.entry_id,
            "namespace": entry.namespace,
            "action": entry.action,
            "object_id": entry.object_id,
            "payload": entry.payload,
            "author": entry.author,
            "timestamp": entry.timestamp,
        }));
        assert_eq!(entry_signing_message(&entry), expected);
        assert_eq!(
            entry_signing_message(&entry),
            entry_signing_message(&entry),
            "entry signing message must be deterministic"
        );
    }

    #[test]
    fn governance_vote_message_is_canonical() {
        let vote: GovernanceVote = serde_json::from_value(serde_json::json!({
            "proposal_id": "proposal-1",
            "validator": "validator-alpha",
            "vote": "Yes",
            "signature": "ed25519:ff",
            "cast_at": "2025-01-15T12:00:00Z"
        }))
        .expect("vote fixture");
        let message = governance_vote_message(&vote);
        assert!(message.contains("\"proposal_id\":\"proposal-1\""));
        assert!(message.contains("\"validator\":\"validator-alpha\""));
        assert!(message.contains("\"vote\":\"Yes\""));
        assert_eq!(message, governance_vote_message(&vote));
    }
}
