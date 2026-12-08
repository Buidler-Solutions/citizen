use std::fs;
use std::path::Path;

use chrono::Utc;
use citizen_crypto::hash_block_header;
use citizen_storage::LedgerStorage;
use citizen_types::{Block, ProtocolError};
use serde::{Deserialize, Serialize};

pub const GENESIS_FORMAT: &str = "citizen-genesis/v1";

/// Portable description of a chain root. Every node that must join the same
/// chain has to start from this exact block, so it is exported once from the
/// founding node and distributed to everyone else.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GenesisRecord {
    pub format: String,
    pub network_id: String,
    pub exported_at: i64,
    pub genesis_hash: String,
    pub content_hash: String,
    pub block: Block,
}

#[derive(Clone, Debug, Serialize)]
pub struct GenesisSummary {
    pub network_id: String,
    pub genesis_hash: String,
}

/// Hash of the exact serialized block, so edits to entries (which the header
/// hash does not cover) are still detected on load.
fn content_hash(block: &Block) -> Result<String, ProtocolError> {
    let bytes = citizen_crypto::canonical_json_bytes(block)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn export_genesis<S: LedgerStorage>(
    storage: &S,
    network_id: &str,
    output: &Path,
) -> Result<GenesisSummary, ProtocolError> {
    let block = storage.get_block(0)?.ok_or_else(|| {
        ProtocolError::StorageError("local chain has no genesis block".into())
    })?;
    let genesis_hash = hash_block_header(&block.header);
    let content_hash = content_hash(&block)?;

    let record = GenesisRecord {
        format: GENESIS_FORMAT.to_string(),
        network_id: network_id.to_string(),
        exported_at: Utc::now().timestamp(),
        genesis_hash: genesis_hash.clone(),
        content_hash,
        block,
    };

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                ProtocolError::StorageError(format!("cannot create {}: {err}", parent.display()))
            })?;
        }
    }
    let encoded = serde_json::to_vec_pretty(&record)
        .map_err(|err| ProtocolError::storage(format!("cannot encode genesis: {err}")))?;
    fs::write(output, encoded).map_err(|err| {
        ProtocolError::StorageError(format!("cannot write {}: {err}", output.display()))
    })?;

    Ok(GenesisSummary {
        network_id: network_id.to_string(),
        genesis_hash,
    })
}

/// Read and validate a genesis record. The embedded hash must match the block,
/// so a truncated or edited file is rejected before it reaches storage.
pub fn load_genesis(path: &Path, expected_network_id: &str) -> Result<(Block, String), ProtocolError> {
    let raw = fs::read(path).map_err(|err| {
        ProtocolError::StorageError(format!("cannot read {}: {err}", path.display()))
    })?;
    let record: GenesisRecord = serde_json::from_slice(&raw)
        .map_err(|err| ProtocolError::storage(format!("invalid genesis JSON: {err}")))?;

    if record.format != GENESIS_FORMAT {
        return Err(ProtocolError::ValidationFailed(format!(
            "unsupported genesis format '{}', expected '{GENESIS_FORMAT}'",
            record.format
        )));
    }
    if record.block.header.height != 0 {
        return Err(ProtocolError::ValidationFailed(format!(
            "genesis record contains block at height {}, expected 0",
            record.block.header.height
        )));
    }
    if record.network_id != expected_network_id {
        return Err(ProtocolError::ValidationFailed(format!(
            "genesis belongs to network '{}' but this node is configured for '{}'",
            record.network_id, expected_network_id
        )));
    }
    let computed = hash_block_header(&record.block.header);
    if computed != record.genesis_hash {
        return Err(ProtocolError::ConsensusViolation(format!(
            "genesis hash mismatch: file declares {} but block hashes to {computed}",
            record.genesis_hash
        )));
    }
    let computed_content = content_hash(&record.block)?;
    if computed_content != record.content_hash {
        return Err(ProtocolError::ConsensusViolation(format!(
            "genesis content hash mismatch: file declares {} but block content hashes to {computed_content}",
            record.content_hash
        )));
    }

    Ok((record.block, computed))
}

/// Install the genesis block on a node that has none, or confirm the existing
/// genesis is the same chain root.
pub fn install_genesis<S: LedgerStorage>(
    storage: &S,
    path: &Path,
    expected_network_id: &str,
) -> Result<String, ProtocolError> {
    let (block, genesis_hash) = load_genesis(path, expected_network_id)?;

    if let Some(existing) = storage.get_block(0)? {
        let existing_hash = hash_block_header(&existing.header);
        if existing_hash != genesis_hash {
            return Err(ProtocolError::ConsensusViolation(format!(
                "local genesis {existing_hash} does not match genesis_source {genesis_hash}"
            )));
        }
        return Ok(existing_hash);
    }

    storage.store_block(block)?;
    Ok(genesis_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use citizen_storage::MemoryStorage;
    use citizen_types::{BlockHeader, CommitProof, LedgerEntry, PrivacyMode};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn genesis_block(seed: i64) -> Block {
        Block {
            header: BlockHeader {
                height: 0,
                prev_hash: "genesis".to_string(),
                entry_root: "root".to_string(),
                proposer: "greenarmor".to_string(),
                timestamp: seed,
                commit_proof: CommitProof {
                    aggregated_signature: "genesis".to_string(),
                    participant_ids: Default::default(),
                    proof_scheme: None,
                },
            },
            entries: vec![LedgerEntry {
                entry_id: Uuid::new_v4(),
                namespace: "genesis.declaration".to_string(),
                action: "DECLARE".to_string(),
                object_id: "genesis:0".to_string(),
                payload: serde_json::json!({"message": "test"}),
                author: "greenarmor".to_string(),
                signature: "genesis".to_string(),
                timestamp: seed,
                privacy_flag: false,
                privacy_mode: PrivacyMode::None,
                payload_commitment: None,
                ciphertext_hex: None,
                nonce_hex: None,
                salt_hex: None,
                kdf_params: None,
                consent_receipt: None,
                authorized_readers: Vec::new(),
                custodian_policy_id: None,
                field_reader_acls: BTreeMap::new(),
                key_wrapped_secrets: Vec::new(),
                revocation_events: Vec::new(),
            }],
        }
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "citizen-genesis-{name}-{}-{}.json",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        path
    }

    #[test]
    fn exports_and_installs_the_same_genesis() {
        let source = MemoryStorage::new();
        source.store_block(genesis_block(1_700_000_000)).unwrap();
        let path = temp_path("roundtrip");
        let exported = export_genesis(&source, "citizen-localnet", &path).unwrap();

        let target = MemoryStorage::new();
        let installed = install_genesis(&target, &path, "citizen-localnet").unwrap();
        assert_eq!(installed, exported.genesis_hash);
        assert_eq!(
            hash_block_header(&target.get_block(0).unwrap().unwrap().header),
            exported.genesis_hash
        );

        // Re-installing the same genesis on the same node is a no-op.
        assert_eq!(
            install_genesis(&target, &path, "citizen-localnet").unwrap(),
            exported.genesis_hash
        );

        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_genesis_from_another_chain() {
        let source = MemoryStorage::new();
        source.store_block(genesis_block(1_700_000_000)).unwrap();
        let path = temp_path("conflict");
        export_genesis(&source, "citizen-localnet", &path).unwrap();

        let target = MemoryStorage::new();
        target.store_block(genesis_block(1_800_000_000)).unwrap();
        let err = install_genesis(&target, &path, "citizen-localnet").unwrap_err();
        assert!(err.to_string().contains("does not match genesis_source"));

        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_wrong_network() {
        let source = MemoryStorage::new();
        source.store_block(genesis_block(1_700_000_000)).unwrap();
        let path = temp_path("network");
        export_genesis(&source, "citizen-mainnet", &path).unwrap();

        let target = MemoryStorage::new();
        let err = install_genesis(&target, &path, "citizen-localnet").unwrap_err();
        assert!(err.to_string().contains("belongs to network"));

        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_tampered_record() {
        let source = MemoryStorage::new();
        source.store_block(genesis_block(1_700_000_000)).unwrap();
        let path = temp_path("tampered");
        export_genesis(&source, "citizen-localnet", &path).unwrap();

        let mut record: GenesisRecord =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record.block.entries[0].payload = serde_json::json!({"message": "edited"});
        fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

        let target = MemoryStorage::new();
        let err = install_genesis(&target, &path, "citizen-localnet").unwrap_err();
        assert!(
            err.to_string().contains("content hash mismatch"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_file(path);
    }
}
