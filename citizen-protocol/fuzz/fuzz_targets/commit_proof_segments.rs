#![no_main]

use citizen_crypto::{verify_commit_proof, KeyRegistry};
use citizen_pqsign::HybridSigningKey;
use citizen_types::{BlockHeader, CommitProof};
use libfuzzer_sys::fuzz_target;
use std::collections::BTreeSet;
use std::sync::OnceLock;

fn registry() -> &'static KeyRegistry {
    static REGISTRY: OnceLock<KeyRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let registry = KeyRegistry::new();
        let seed = [7u8; 32];
        let ed25519 = ed25519_dalek::SigningKey::from_bytes(&seed);
        registry.insert("validator-a".to_string(), ed25519.verifying_key());
        let hybrid = HybridSigningKey::from_seeds(&"a1".repeat(32), &"a2".repeat(32))
            .expect("fixed hybrid key");
        registry.insert_hybrid("validator-b".to_string(), hybrid.verifying_key());
        registry
    })
}

fuzz_target!(|data: &[u8]| {
    let aggregated_signature = String::from_utf8_lossy(data).into_owned();
    let proof_scheme = match data.first() {
        Some(0) => None,
        Some(1) => Some("ed25519".to_string()),
        Some(2) => Some("hybrid-ed25519-mldsa65".to_string()),
        _ => Some(String::from_utf8_lossy(data).into_owned()),
    };
    let mut participant_ids = BTreeSet::new();
    participant_ids.insert("validator-a".to_string());
    participant_ids.insert("validator-b".to_string());
    let proof = CommitProof {
        aggregated_signature,
        participant_ids,
        proof_scheme,
    };
    let header = BlockHeader {
        height: 1,
        prev_hash: "prev".to_string(),
        entry_root: "root".to_string(),
        proposer: "validator-a".to_string(),
        timestamp: 1,
        commit_proof: proof.clone(),
    };
    let _ = verify_commit_proof(registry(), &header, &proof);
});
