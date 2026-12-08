use super::runtime_identity::{
    ACTIVE_MANIFEST_KEYS, REQUIRE_DUAL_SIGNATURE_DURING_TRANSITION, REVOKED_MANIFEST_KEYS,
    TRANSITION_DUAL_SIGNATURE_UNTIL_UNIX_SECS, TRANSITION_MANIFEST_KEYS,
};
use super::AdmissionError;
use citizen_crypto::{parse_verifying_key, verify_signature};
use citizen_pqsign::{
    verify_hybrid, HybridVerifyingKey, HYBRID_SIGNATURE_SCHEME_LABEL, MANIFEST_SIGNING_DOMAIN,
};
use ed25519_dalek::Signature;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

const SAMPLE_MANIFEST_PATH_PLACEHOLDER: &str = "REPLACE_WITH_SIGNED_MANIFEST_JSON_PATH";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestPayload {
    pub network_id: String,
    pub genesis_hash: String,
    pub boot_nodes: Vec<String>,
    pub validator_allowlist: Vec<ManifestValidator>,
    pub issued_at: i64,
    pub version: u64,
    pub manifest_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestValidator {
    pub validator_id: String,
    pub public_key: String,
}

/// One manifest signature. `key_id` is the Ed25519 public key hex when
/// `algorithm` is `ed25519` and the concatenated hybrid public key hex when it
/// is `hybrid-ed25519-mldsa65`, so the active, transition, and revoked key
/// allowlists work the same way for both schemes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestSignature {
    pub key_id: String,
    pub algorithm: String,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManifestSignatureAlgorithm {
    Ed25519,
    Hybrid,
}

impl ManifestSignatureAlgorithm {
    fn parse(algorithm: &str) -> Result<Self, AdmissionError> {
        match algorithm {
            "ed25519" => Ok(Self::Ed25519),
            HYBRID_SIGNATURE_SCHEME_LABEL => Ok(Self::Hybrid),
            other => Err(AdmissionError::UnsupportedManifestAlgorithm(
                other.to_string(),
            )),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedManifest {
    pub payload: ManifestPayload,
    pub signatures: Vec<ManifestSignature>,
}

/// Comma-separated hex keys from the environment, e.g.
/// `CITIZEN_MANIFEST_ACTIVE_KEYS=<hex>,<hex>`.
fn runtime_manifest_keys(var: &str) -> Vec<String> {
    std::env::var(var)
        .ok()
        .map(|raw| parse_manifest_key_list(&raw))
        .unwrap_or_default()
}

fn parse_manifest_key_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Clone, Debug)]
struct ManifestKeyPolicy<'a> {
    active: HashSet<&'a str>,
    transition: HashSet<&'a str>,
    revoked: HashSet<&'a str>,
    require_dual_signature_during_transition: bool,
    dual_signature_until_unix_secs: Option<i64>,
}

impl SignedManifest {
    pub fn load(path: &Path) -> Result<Self, AdmissionError> {
        if uses_sample_manifest_placeholder(path) {
            return Err(AdmissionError::ManifestPathPlaceholder {
                path: path.to_path_buf(),
            });
        }

        let bytes = std::fs::read(path).map_err(|source| AdmissionError::ManifestRead {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(AdmissionError::ManifestParse)
    }

    pub fn canonical_payload_bytes(&self) -> Result<Vec<u8>, AdmissionError> {
        // Sorted-key canonical JSON, matching scripts/generate_signed_manifest.sh
        // and the other canonical encodings in citizen_crypto.
        let value = serde_json::to_value(&self.payload)
            .map_err(AdmissionError::ManifestCanonicalization)?;
        Ok(citizen_crypto::canonical_json(&value).into_bytes())
    }

    pub fn digest_hex(&self) -> Result<String, AdmissionError> {
        let payload = self.canonical_payload_bytes()?;
        Ok(blake3::hash(&payload).to_hex().to_string())
    }

    pub fn verify_freshness(
        &self,
        now_unix_secs: i64,
        max_age_secs: i64,
        max_future_skew_secs: i64,
    ) -> Result<(), AdmissionError> {
        if self.payload.issued_at > now_unix_secs + max_future_skew_secs {
            return Err(AdmissionError::ManifestIssuedInFuture {
                issued_at: self.payload.issued_at,
                now: now_unix_secs,
            });
        }

        if now_unix_secs - self.payload.issued_at > max_age_secs {
            return Err(AdmissionError::ManifestExpired {
                issued_at: self.payload.issued_at,
                now: now_unix_secs,
                max_age_secs,
            });
        }

        Ok(())
    }

    pub fn verify_signatures(&self) -> Result<(), AdmissionError> {
        let now_unix_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        self.verify_signatures_at(now_unix_secs)
    }

    pub fn verify_signatures_at(&self, now_unix_secs: i64) -> Result<(), AdmissionError> {
        // Trusted signer keys come from the compiled identity plus optional
        // runtime configuration, so operators can rotate the issuer without a
        // rebuild. Without any configured key the manifest signature is only
        // checked for self-consistency, which is not an authority gate.
        let active_keys: Vec<String> = ACTIVE_MANIFEST_KEYS
            .iter()
            .map(|key| key.to_string())
            .chain(runtime_manifest_keys("CITIZEN_MANIFEST_ACTIVE_KEYS"))
            .collect();
        let transition_keys: Vec<String> = TRANSITION_MANIFEST_KEYS
            .iter()
            .map(|key| key.to_string())
            .chain(runtime_manifest_keys("CITIZEN_MANIFEST_TRANSITION_KEYS"))
            .collect();
        let revoked_keys: Vec<String> = REVOKED_MANIFEST_KEYS
            .iter()
            .map(|key| key.to_string())
            .chain(runtime_manifest_keys("CITIZEN_MANIFEST_REVOKED_KEYS"))
            .collect();

        let policy = ManifestKeyPolicy {
            active: active_keys.iter().map(String::as_str).collect(),
            transition: transition_keys.iter().map(String::as_str).collect(),
            revoked: revoked_keys.iter().map(String::as_str).collect(),
            require_dual_signature_during_transition: REQUIRE_DUAL_SIGNATURE_DURING_TRANSITION,
            dual_signature_until_unix_secs: TRANSITION_DUAL_SIGNATURE_UNTIL_UNIX_SECS,
        };
        self.verify_signatures_with_policy(&policy, now_unix_secs)
    }

    fn verify_signatures_with_policy(
        &self,
        policy: &ManifestKeyPolicy<'_>,
        now_unix_secs: i64,
    ) -> Result<(), AdmissionError> {
        if self.signatures.is_empty() {
            return Err(AdmissionError::InvalidManifestSignature(
                "manifest has no signatures".into(),
            ));
        }

        let enforce_key_policy = !policy.active.is_empty()
            || !policy.transition.is_empty()
            || !policy.revoked.is_empty();
        let payload = self.canonical_payload_bytes()?;
        let mut valid = 0usize;
        let mut valid_active = 0usize;
        let mut valid_transition = 0usize;

        for signature in &self.signatures {
            let algorithm = ManifestSignatureAlgorithm::parse(&signature.algorithm)?;

            if policy.revoked.contains(signature.key_id.as_str()) {
                return Err(AdmissionError::UntrustedManifestKey(
                    signature.key_id.clone(),
                ));
            }

            if enforce_key_policy
                && !policy.active.contains(signature.key_id.as_str())
                && !policy.transition.contains(signature.key_id.as_str())
            {
                return Err(AdmissionError::UntrustedManifestKey(
                    signature.key_id.clone(),
                ));
            }

            let signature_valid = match algorithm {
                ManifestSignatureAlgorithm::Ed25519 => {
                    let verifying_key = parse_verifying_key(&signature.key_id)
                        .map_err(|e| AdmissionError::InvalidManifestSignature(e.to_string()))?;
                    let signature_bytes = hex::decode(&signature.signature)
                        .map_err(|e| AdmissionError::InvalidManifestSignature(e.to_string()))?;
                    let parsed_sig = Signature::from_slice(&signature_bytes)
                        .map_err(|e| AdmissionError::InvalidManifestSignature(e.to_string()))?;
                    verify_signature(&verifying_key, &payload, &parsed_sig)
                }
                ManifestSignatureAlgorithm::Hybrid => {
                    let verifying_key =
                        HybridVerifyingKey::from_public_key_hex(&signature.key_id)
                            .map_err(|e| AdmissionError::InvalidManifestSignature(e.to_string()))?;
                    verify_hybrid(
                        &verifying_key,
                        MANIFEST_SIGNING_DOMAIN,
                        &payload,
                        &signature.signature,
                    )
                    .is_ok()
                }
            };

            if signature_valid {
                valid += 1;
                if policy.active.contains(signature.key_id.as_str()) {
                    valid_active += 1;
                }
                if policy.transition.contains(signature.key_id.as_str()) {
                    valid_transition += 1;
                }
            }
        }

        if valid == 0 {
            return Err(AdmissionError::InvalidManifestSignature(
                "no valid signatures over canonical payload".into(),
            ));
        }

        if enforce_key_policy && valid_active == 0 {
            if valid_transition > 0 && transition_window_closed(policy, now_unix_secs) {
                return Err(AdmissionError::ManifestOldSignatureAfterCutoff);
            }
            return Err(AdmissionError::InvalidManifestSignature(
                "manifest is missing a valid active-key signature".into(),
            ));
        }

        if requires_transition_signature(policy, now_unix_secs) && valid_transition == 0 {
            return Err(AdmissionError::ManifestTransitionSignatureRequired);
        }

        Ok(())
    }
}

fn uses_sample_manifest_placeholder(path: &Path) -> bool {
    path.file_name()
        .and_then(|component| component.to_str())
        .is_some_and(|component| component == SAMPLE_MANIFEST_PATH_PLACEHOLDER)
}

fn transition_window_closed(policy: &ManifestKeyPolicy<'_>, now_unix_secs: i64) -> bool {
    policy
        .dual_signature_until_unix_secs
        .is_some_and(|cutoff| now_unix_secs > cutoff)
}

fn requires_transition_signature(policy: &ManifestKeyPolicy<'_>, now_unix_secs: i64) -> bool {
    if policy.transition.is_empty() || !policy.require_dual_signature_during_transition {
        return false;
    }

    match policy.dual_signature_until_unix_secs {
        Some(cutoff) => now_unix_secs <= cutoff,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use citizen_pqsign::{sign_hybrid, HybridSigningKey};
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn canonical_payload_encoding_is_deterministic() {
        let (active_signer, active_key_id) = test_keypair("active");
        let manifest = signed_manifest(vec![(active_signer, active_key_id)]);

        let bytes_a = manifest
            .canonical_payload_bytes()
            .expect("canonical payload bytes should encode");
        let bytes_b = manifest
            .canonical_payload_bytes()
            .expect("canonical payload bytes should encode");

        assert_eq!(bytes_a, bytes_b);
        assert_eq!(
            blake3::hash(&bytes_a).to_hex().to_string(),
            manifest.digest_hex().expect("digest should compute")
        );
    }

    #[test]
    fn rejects_unsigned_manifest() {
        let manifest = SignedManifest {
            payload: ManifestPayload {
                network_id: "citizen-localnet".into(),
                genesis_hash: "genesis".into(),
                boot_nodes: vec![],
                validator_allowlist: vec![],
                issued_at: 100,
                version: 1,
                manifest_id: "manifest".into(),
            },
            signatures: vec![],
        };

        let result = manifest.verify_signatures_at(100);
        assert!(matches!(
            result,
            Err(AdmissionError::InvalidManifestSignature(message)) if message.contains("no signatures")
        ));
    }

    #[test]
    fn rejects_manifest_with_unsupported_signature_algorithm() {
        let (active_signer, active_key_id) = test_keypair("active");
        let mut manifest = signed_manifest(vec![(active_signer, active_key_id)]);
        manifest.signatures[0].algorithm = "rsa-pss".to_string();

        let result = manifest.verify_signatures_at(100);
        assert!(matches!(
            result,
            Err(AdmissionError::UnsupportedManifestAlgorithm(algorithm)) if algorithm == "rsa-pss"
        ));
    }

    #[test]
    fn accepts_hybrid_manifest_signature() {
        let key = hybrid_test_key("hybrid");
        let manifest = hybrid_signed_manifest(&key, test_payload());

        manifest
            .verify_signatures_at(100)
            .expect("hybrid manifest signature should be accepted");
    }

    #[test]
    fn rejects_tampered_hybrid_manifest_signature() {
        let key = hybrid_test_key("hybrid");
        let mut manifest = hybrid_signed_manifest(&key, test_payload());
        manifest.payload.version = 2;

        let result = manifest.verify_signatures_at(100);
        assert!(matches!(
            result,
            Err(AdmissionError::InvalidManifestSignature(message))
                if message.contains("no valid signatures")
        ));
    }

    #[test]
    fn rejects_hybrid_signature_whose_key_id_is_not_a_hybrid_key() {
        let key = hybrid_test_key("hybrid");
        let mut manifest = hybrid_signed_manifest(&key, test_payload());
        manifest.signatures[0].key_id = "ab".repeat(32);

        let result = manifest.verify_signatures_at(100);
        assert!(matches!(
            result,
            Err(AdmissionError::InvalidManifestSignature(_))
        ));
    }

    #[test]
    fn dual_signature_window_accepts_ed25519_and_hybrid_pair() {
        let (active_signer, active_key_id) = test_keypair("active");
        let hybrid = hybrid_test_key("transition");
        let hybrid_key_id = hybrid.verifying_key().public_key_hex();
        let payload = test_payload();
        let payload_bytes = canonical_payload_bytes(&payload);
        let manifest = SignedManifest {
            payload,
            signatures: vec![
                ManifestSignature {
                    key_id: active_key_id.clone(),
                    algorithm: "ed25519".into(),
                    signature: hex::encode(active_signer.sign(&payload_bytes).to_bytes()),
                },
                ManifestSignature {
                    key_id: hybrid_key_id.clone(),
                    algorithm: HYBRID_SIGNATURE_SCHEME_LABEL.into(),
                    signature: sign_hybrid(&hybrid, MANIFEST_SIGNING_DOMAIN, &payload_bytes),
                },
            ],
        };
        let policy = policy(vec![&active_key_id], vec![&hybrid_key_id], i64::MAX);

        manifest
            .verify_signatures_with_policy(&policy, 100)
            .expect("active ed25519 plus transition hybrid should satisfy dual signing");

        let hybrid_only = SignedManifest {
            payload: manifest.payload.clone(),
            signatures: vec![manifest.signatures[1].clone()],
        };
        assert!(matches!(
            hybrid_only.verify_signatures_with_policy(&policy, 100),
            Err(AdmissionError::InvalidManifestSignature(message))
                if message.contains("missing a valid active-key signature")
        ));
    }

    #[test]
    fn placeholder_detection_matches_full_path_component_only() {
        assert!(uses_sample_manifest_placeholder(Path::new(
            "REPLACE_WITH_SIGNED_MANIFEST_JSON_PATH"
        )));
        assert!(uses_sample_manifest_placeholder(Path::new(
            "/tmp/REPLACE_WITH_SIGNED_MANIFEST_JSON_PATH"
        )));
        assert!(!uses_sample_manifest_placeholder(Path::new(
            "/tmp/prefix_REPLACE_WITH_SIGNED_MANIFEST_JSON_PATH.json"
        )));
    }

    #[test]
    fn key_list_parsing_trims_and_drops_empty_entries() {
        assert_eq!(
            parse_manifest_key_list(" aa , bb ,, "),
            vec!["aa".to_string(), "bb".to_string()]
        );
        assert!(parse_manifest_key_list("   ").is_empty());
    }

    #[test]
    fn trusted_signer_is_accepted_and_rogue_signer_rejected() {
        let signer = ed25519_dalek::SigningKey::from_bytes(&[31u8; 32]);
        let rogue = ed25519_dalek::SigningKey::from_bytes(&[32u8; 32]);
        let signer_key_id = hex::encode(signer.verifying_key().to_bytes());
        let rogue_key_id = hex::encode(rogue.verifying_key().to_bytes());

        let payload = ManifestPayload {
            network_id: "citizen-testnet".into(),
            genesis_hash: "genesis".into(),
            boot_nodes: vec![],
            validator_allowlist: vec![ManifestValidator {
                validator_id: "validator-a".into(),
                public_key: signer_key_id.clone(),
            }],
            issued_at: 1_700_000_000,
            version: 1,
            manifest_id: "m-1".into(),
        };

        let sign = |key: &ed25519_dalek::SigningKey| {
            let mut manifest = SignedManifest {
                payload: payload.clone(),
                signatures: vec![],
            };
            let canonical = manifest.canonical_payload_bytes().expect("canonical");
            use ed25519_dalek::Signer;
            manifest.signatures = vec![ManifestSignature {
                key_id: hex::encode(key.verifying_key().to_bytes()),
                algorithm: "ed25519".into(),
                signature: hex::encode(key.sign(&canonical).to_bytes()),
            }];
            manifest
        };

        let policy = ManifestKeyPolicy {
            active: [signer_key_id.as_str()].into_iter().collect(),
            transition: HashSet::new(),
            revoked: HashSet::new(),
            require_dual_signature_during_transition: false,
            dual_signature_until_unix_secs: None,
        };

        sign(&signer)
            .verify_signatures_with_policy(&policy, 1_700_000_100)
            .expect("trusted signer must verify");

        let err = sign(&rogue)
            .verify_signatures_with_policy(&policy, 1_700_000_100)
            .expect_err("rogue signer must be rejected");
        assert!(
            err.to_string().contains(&rogue_key_id),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn transition_window_requires_transition_signature() {
        let (active_signer, active_key_id) = test_keypair("active");
        let (_, transition_key_id) = test_keypair("transition");
        let manifest = signed_manifest(vec![(active_signer, active_key_id.clone())]);
        let now = 200;
        let policy = policy(
            vec![active_key_id.as_str()],
            vec![transition_key_id.as_str()],
            now,
        );

        let result = manifest.verify_signatures_with_policy(&policy, now);
        assert!(matches!(
            result,
            Err(AdmissionError::ManifestTransitionSignatureRequired)
        ));
    }

    #[test]
    fn post_cutoff_rejects_old_only_transition_signatures() {
        let (_, active_key_id) = test_keypair("active");
        let (transition_signer, transition_key_id) = test_keypair("transition");
        let manifest = signed_manifest(vec![(transition_signer, transition_key_id.clone())]);
        let now = 500;
        let policy = policy(
            vec![active_key_id.as_str()],
            vec![transition_key_id.as_str()],
            100,
        );

        let result = manifest.verify_signatures_with_policy(&policy, now);
        assert!(matches!(
            result,
            Err(AdmissionError::ManifestOldSignatureAfterCutoff)
        ));
    }

    #[test]
    fn revoked_key_signature_rejected_even_during_transition_window() {
        let (_, active_key_id) = test_keypair("active");
        let (transition_signer, transition_key_id) = test_keypair("transition");
        let manifest = signed_manifest(vec![(transition_signer, transition_key_id.clone())]);
        let now = 150;
        let policy = ManifestKeyPolicy {
            active: vec![active_key_id.as_str()].into_iter().collect(),
            transition: vec![transition_key_id.as_str()].into_iter().collect(),
            revoked: vec![transition_key_id.as_str()].into_iter().collect(),
            require_dual_signature_during_transition: true,
            dual_signature_until_unix_secs: Some(200),
        };

        let result = manifest.verify_signatures_with_policy(&policy, now);
        assert!(matches!(
            result,
            Err(AdmissionError::UntrustedManifestKey(key_id)) if key_id == transition_key_id
        ));
    }

    fn policy<'a>(
        active: Vec<&'a str>,
        transition: Vec<&'a str>,
        cutoff: i64,
    ) -> ManifestKeyPolicy<'a> {
        ManifestKeyPolicy {
            active: active.into_iter().collect(),
            transition: transition.into_iter().collect(),
            revoked: HashSet::new(),
            require_dual_signature_during_transition: true,
            dual_signature_until_unix_secs: Some(cutoff),
        }
    }

    fn signed_manifest(signers: Vec<(SigningKey, String)>) -> SignedManifest {
        let payload = test_payload();
        let payload_bytes = canonical_payload_bytes(&payload);
        let signatures = signers
            .into_iter()
            .map(|(signer, key_id)| ManifestSignature {
                key_id,
                algorithm: "ed25519".into(),
                signature: hex::encode(signer.sign(&payload_bytes).to_bytes()),
            })
            .collect();

        SignedManifest {
            payload,
            signatures,
        }
    }

    fn test_payload() -> ManifestPayload {
        ManifestPayload {
            network_id: "citizen-localnet".into(),
            genesis_hash: "genesis".into(),
            boot_nodes: vec![],
            validator_allowlist: vec![],
            issued_at: 100,
            version: 1,
            manifest_id: "manifest".into(),
        }
    }

    fn canonical_payload_bytes(payload: &ManifestPayload) -> Vec<u8> {
        let value = serde_json::to_value(payload).expect("payload value");
        citizen_crypto::canonical_json(&value).into_bytes()
    }

    fn hybrid_test_key(seed: &str) -> HybridSigningKey {
        let ed25519_seed = blake3::hash(seed.as_bytes()).to_hex().to_string();
        let mldsa_seed = blake3::hash(format!("{seed}-mldsa").as_bytes())
            .to_hex()
            .to_string();
        HybridSigningKey::from_seeds(&ed25519_seed, &mldsa_seed).expect("hybrid test key")
    }

    fn hybrid_manifest_signature(
        key: &HybridSigningKey,
        payload: &ManifestPayload,
    ) -> ManifestSignature {
        ManifestSignature {
            key_id: key.verifying_key().public_key_hex(),
            algorithm: HYBRID_SIGNATURE_SCHEME_LABEL.into(),
            signature: sign_hybrid(key, MANIFEST_SIGNING_DOMAIN, &canonical_payload_bytes(payload)),
        }
    }

    fn hybrid_signed_manifest(
        key: &HybridSigningKey,
        payload: ManifestPayload,
    ) -> SignedManifest {
        let signature = hybrid_manifest_signature(key, &payload);
        SignedManifest {
            payload,
            signatures: vec![signature],
        }
    }

    fn test_keypair(seed: &str) -> (SigningKey, String) {
        let seed_hash = blake3::hash(seed.as_bytes());
        let signer = SigningKey::from_bytes(seed_hash.as_bytes());
        let key_id = hex::encode(signer.verifying_key().to_bytes());
        (signer, key_id)
    }
}
