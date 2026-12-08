use std::fs;
use std::path::Path;

use chrono::Utc;
use citizen_crypto::hash_block_header;
use citizen_ledger::Ledger;
use citizen_storage::LedgerStorage;
use citizen_types::{Block, ProtocolError};
use serde::{Deserialize, Serialize};

pub const BUNDLE_FORMAT: &str = "citizen-offline-block-bundle/v1";

/// A self-contained, verifiable slice of the chain that can be carried on
/// removable media and imported by a node that has no network connectivity.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockBundle {
    pub format: String,
    pub network_id: String,
    pub exported_at: i64,
    pub from_height: u64,
    pub to_height: u64,
    pub genesis_hash: String,
    pub tip_hash: String,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BundleSummary {
    pub from_height: u64,
    pub to_height: u64,
    pub blocks: usize,
    pub local_height: u64,
}

/// Write blocks `from_height..=to_height` to `output` as a signed-history bundle.
///
/// Every block is written verbatim, including its commit proof, so the importer
/// can re-verify quorum signatures instead of trusting the exporting node.
pub fn export_bundle<S: LedgerStorage>(
    storage: &S,
    network_id: &str,
    from_height: u64,
    to_height: u64,
    output: &Path,
) -> Result<BundleSummary, ProtocolError> {
    if from_height > to_height {
        return Err(ProtocolError::ValidationFailed(format!(
            "invalid block range: from {from_height} is greater than to {to_height}"
        )));
    }
    let latest_height = storage.latest_height()?;
    if to_height > latest_height {
        return Err(ProtocolError::ValidationFailed(format!(
            "requested range ends at {to_height} but local chain tip is {latest_height}"
        )));
    }

    let mut blocks = Vec::with_capacity((to_height - from_height + 1) as usize);
    for height in from_height..=to_height {
        let block = storage.get_block(height)?.ok_or_else(|| {
            ProtocolError::StorageError(format!("missing block at height {height}"))
        })?;
        blocks.push(block);
    }

    let genesis = storage
        .get_block(0)?
        .ok_or_else(|| ProtocolError::StorageError("local chain has no genesis block".into()))?;
    let tip = blocks
        .last()
        .ok_or_else(|| ProtocolError::ValidationFailed("empty block range".into()))?;

    let bundle = BlockBundle {
        format: BUNDLE_FORMAT.to_string(),
        network_id: network_id.to_string(),
        exported_at: Utc::now().timestamp(),
        from_height,
        to_height,
        genesis_hash: hash_block_header(&genesis.header),
        tip_hash: hash_block_header(&tip.header),
        blocks,
    };

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                ProtocolError::StorageError(format!("cannot create {}: {err}", parent.display()))
            })?;
        }
    }
    let encoded = serde_json::to_vec_pretty(&bundle)
        .map_err(|err| ProtocolError::storage(format!("cannot encode bundle: {err}")))?;
    fs::write(output, encoded).map_err(|err| {
        ProtocolError::StorageError(format!("cannot write {}: {err}", output.display()))
    })?;

    Ok(BundleSummary {
        from_height,
        to_height,
        blocks: (to_height - from_height + 1) as usize,
        local_height: latest_height,
    })
}

/// Import a bundle into a local chain.
///
/// Blocks are applied through `Ledger::apply_block`, which re-checks quorum
/// commit proofs, the prev_hash link and namespace policies. Blocks at or below
/// the local tip are skipped so importing the same bundle twice is a no-op.
pub fn import_bundle<S: LedgerStorage>(
    ledger: &Ledger<S>,
    input_path: &Path,
) -> Result<BundleSummary, ProtocolError> {
    let raw = fs::read(input_path).map_err(|err| {
        ProtocolError::StorageError(format!("cannot read {}: {err}", input_path.display()))
    })?;
    let bundle: BlockBundle = serde_json::from_slice(&raw)
        .map_err(|err| ProtocolError::storage(format!("invalid bundle JSON: {err}")))?;

    if bundle.format != BUNDLE_FORMAT {
        return Err(ProtocolError::ValidationFailed(format!(
            "unsupported bundle format '{}', expected '{BUNDLE_FORMAT}'",
            bundle.format
        )));
    }
    if bundle.blocks.is_empty() {
        return Err(ProtocolError::ValidationFailed(
            "bundle contains no blocks".into(),
        ));
    }

    let local_genesis = ledger.storage().get_block(0)?.ok_or_else(|| {
        ProtocolError::ValidationFailed(
            "local chain has no genesis block; start the node once to initialise it".into(),
        )
    })?;
    let local_genesis_hash = hash_block_header(&local_genesis.header);
    if local_genesis_hash != bundle.genesis_hash {
        return Err(ProtocolError::ValidationFailed(format!(
            "genesis mismatch: bundle was exported from chain {} but this node is on {}",
            bundle.genesis_hash, local_genesis_hash
        )));
    }

    let mut applied = 0u64;
    for block in &bundle.blocks {
        let height = block.header.height;
        let local_height = ledger.storage().latest_height()?;
        if height <= local_height {
            continue;
        }
        let expected = local_height + 1;
        if height != expected {
            return Err(ProtocolError::ValidationFailed(format!(
                "bundle is not contiguous: expected block {expected}, found {height}"
            )));
        }
        ledger.apply_block(block.clone())?;
        applied += 1;
    }

    let local_height = ledger.storage().latest_height()?;
    if local_height >= bundle.to_height {
        let tip = ledger
            .storage()
            .get_block(bundle.to_height)?
            .ok_or_else(|| {
                ProtocolError::StorageError(format!(
                    "missing block at height {} after import",
                    bundle.to_height
                ))
            })?;
        let tip_hash = hash_block_header(&tip.header);
        if tip_hash != bundle.tip_hash {
            return Err(ProtocolError::ConsensusViolation(format!(
                "bundle tip hash mismatch at height {}: expected {}, local chain has {}",
                bundle.to_height, bundle.tip_hash, tip_hash
            )));
        }
    }

    Ok(BundleSummary {
        from_height: bundle.from_height,
        to_height: bundle.to_height,
        blocks: applied as usize,
        local_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use citizen_crypto::{sign_message, KeyRegistry, ValidatorKeypair};
    use citizen_storage::MemoryStorage;
    use citizen_types::{BlockHeader, CommitProof};

    fn genesis_block() -> Block {
        Block {
            header: BlockHeader {
                height: 0,
                prev_hash: "genesis".to_string(),
                entry_root: "EMPTY".to_string(),
                proposer: "greenarmor".to_string(),
                timestamp: 1_700_000_000,
                commit_proof: CommitProof {
                    aggregated_signature: String::new(),
                    participant_ids: Default::default(),
                    proof_scheme: None,
                },
            },
            entries: vec![],
        }
    }

    fn signed_block(height: u64, prev_hash: &str, kp: &ValidatorKeypair) -> Block {
        let mut header = BlockHeader {
            height,
            prev_hash: prev_hash.to_string(),
            entry_root: "EMPTY".to_string(),
            proposer: "validator-alpha".to_string(),
            timestamp: 1_700_000_000 + height as i64,
            commit_proof: CommitProof {
                aggregated_signature: String::new(),
                participant_ids: Default::default(),
                proof_scheme: None,
            },
        };
        let sig = sign_message(kp, hash_block_header(&header).as_bytes());
        header.commit_proof = CommitProof {
            aggregated_signature: format!("validator-alpha:{}", hex::encode(sig.to_bytes())),
            participant_ids: ["validator-alpha".to_string()].into_iter().collect(),
            proof_scheme: None,
        };
        Block {
            header,
            entries: vec![],
        }
    }

    fn ledger_with_genesis(kp: &ValidatorKeypair) -> (Ledger<MemoryStorage>, Arc<MemoryStorage>) {
        let storage = Arc::new(MemoryStorage::new());
        let registry = KeyRegistry::new();
        registry.insert("validator-alpha".to_string(), *kp.verifying_key());
        let ledger = Ledger::new(storage.clone(), registry);
        storage.store_block(genesis_block()).unwrap();
        (ledger, storage)
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "citizen-bundle-{name}-{}-{}.json",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        path
    }

    fn build_chain(
        ledger: &Ledger<MemoryStorage>,
        kp: &ValidatorKeypair,
        heights: u64,
    ) -> Vec<Block> {
        let mut blocks = Vec::new();
        let mut prev = hash_block_header(&genesis_block().header);
        for height in 1..=heights {
            let block = signed_block(height, &prev, kp);
            prev = hash_block_header(&block.header);
            ledger.apply_block(block.clone()).unwrap();
            blocks.push(block);
        }
        blocks
    }

    use std::sync::Arc;

    #[test]
    fn exports_and_imports_blocks_offline() {
        let kp = ValidatorKeypair::generate("validator-alpha".to_string());
        let (source, source_storage) = ledger_with_genesis(&kp);
        build_chain(&source, &kp, 3);

        let path = temp_path("roundtrip");
        let exported =
            export_bundle(source_storage.as_ref(), "citizen-localnet", 1, 3, &path).unwrap();
        assert_eq!(exported.blocks, 3);

        let (target, _target_storage) = ledger_with_genesis(&kp);
        let imported = import_bundle(&target, &path).unwrap();
        assert_eq!(imported.blocks, 3);
        assert_eq!(target.storage().latest_height().unwrap(), 3);

        // Importing twice must be idempotent.
        let again = import_bundle(&target, &path).unwrap();
        assert_eq!(again.blocks, 0);
        assert_eq!(target.storage().latest_height().unwrap(), 3);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_bundle_from_a_different_chain() {
        let kp = ValidatorKeypair::generate("validator-alpha".to_string());
        let (source, source_storage) = ledger_with_genesis(&kp);
        build_chain(&source, &kp, 1);
        let path = temp_path("foreign");
        export_bundle(source_storage.as_ref(), "citizen-localnet", 1, 1, &path).unwrap();

        let other_kp = ValidatorKeypair::generate("validator-alpha".to_string());
        let (foreign_ledger, foreign_storage) = ledger_with_genesis(&other_kp);
        foreign_storage
            .store_block(Block {
                header: BlockHeader {
                    height: 0,
                    prev_hash: "genesis".to_string(),
                    entry_root: "DIFFERENT".to_string(),
                    proposer: "other".to_string(),
                    timestamp: 1,
                    commit_proof: CommitProof {
                        aggregated_signature: String::new(),
                        participant_ids: Default::default(),
                        proof_scheme: None,
                    },
                },
                entries: vec![],
            })
            .unwrap();

        let err = import_bundle(&foreign_ledger, &path).unwrap_err();
        assert!(err.to_string().contains("genesis mismatch"));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_tampered_bundle() {
        let kp = ValidatorKeypair::generate("validator-alpha".to_string());
        let (source, source_storage) = ledger_with_genesis(&kp);
        build_chain(&source, &kp, 2);

        let path = temp_path("tampered");
        export_bundle(source_storage.as_ref(), "citizen-localnet", 1, 2, &path).unwrap();

        let mut bundle: BlockBundle =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        bundle.blocks[0].header.commit_proof = CommitProof {
            aggregated_signature: "local-dev-finality".to_string(),
            participant_ids: Default::default(),
            proof_scheme: None,
        };
        std::fs::write(&path, serde_json::to_vec_pretty(&bundle).unwrap()).unwrap();

        let (target, _target_storage) = ledger_with_genesis(&kp);
        let err = import_bundle(&target, &path).unwrap_err();
        assert!(err.to_string().contains("commit proof"), "unexpected error: {err}");
        assert_eq!(target.storage().latest_height().unwrap(), 0);

        let _ = std::fs::remove_file(path);
    }
}
