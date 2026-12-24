mod admission;
mod genesis;
mod offline_sync;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use chrono::Utc;
use uuid::Uuid;
use citizen_api::{ApiClientProfile, ApiEdgeConfig, ApiServer, MinioOffchainObjectStoreConfig};
use citizen_consensus::{BlockSyncer, ConsensusEngine};
use citizen_crypto::{
    entry_signing_message, hash_block_header, sign_message, verifying_key_to_string,
    KeyRegistry, ValidatorKeypair,
};
use citizen_ledger::Ledger;
use citizen_execution::ExecutionConfig;
use citizen_network::{
    AdmissionControl, ConsensusMessage, HandshakeIdentity, MockNetwork, Network, NetworkLatency,
    QuicNetwork, QuicTlsConfig,
};
use citizen_storage::{LedgerStorage, RocksDbStorage};
use citizen_types::{
    BlockchainMode, Block, BlockHeader, CommitProof, ConsensusConfig, EpochState, LedgerEntry,
    NamespaceRuleset, PrivacyMode, ProtocolError, ValidatorId, ValidatorMetadata,
    ValidatorPerformance, ValidatorSetSnapshot, ValidatorStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;
use tokio::signal;

use admission::{startup::run_preflight, AdmissionContext, AdmissionSettings};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directive = parse_cli_args(env::args());
    let config_path = match directive {
        CliDirective::PrintHelp => {
            print_help();
            return Ok(());
        }
        CliDirective::PrintVersion => {
            println!("citizen-node {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliDirective::Invalid(message) => {
            eprintln!("error: {message}");
            print_help();
            std::process::exit(2);
        }
        CliDirective::ExportBlocks {
            config_path,
            from_height,
            to_height,
            output,
        } => return run_export_blocks(config_path, from_height, to_height, output),
        CliDirective::ImportBlocks { config_path, input } => {
            return run_import_blocks(config_path, input)
        }
        CliDirective::ExportGenesis { config_path, output } => {
            return run_export_genesis(config_path, output)
        }
        CliDirective::Run { config_path } => config_path,
    };

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(false)
        .init();

    let config = NodeConfig::load(&config_path).unwrap_or_default();

    tracing::info!("validator_id" = %config.validator_id, "block_time_ms" = config.block_time_millis, "quorum_bps" = config.quorum_bps, "loaded_config" = %config_path.display());

    let storage_path = config
        .data_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("data"));
    let storage = Arc::new(RocksDbStorage::open(storage_path)?);

    // Install the shared genesis before admission preflight runs, so the
    // handshake identity is derived from the real chain root instead of the
    // empty-chain placeholder.
    if let Some(source) = config.genesis_source.clone() {
        let genesis_hash = genesis::install_genesis(storage.as_ref(), &source, &config.network_id)
            .map_err(|err| anyhow::anyhow!("genesis_source rejected: {err}"))?;
        tracing::info!(
            path = %source.display(),
            genesis_hash = %genesis_hash,
            "genesis synchronized from genesis_source"
        );
    }

    config
        .validate_signing_scheme_consistency()
        .map_err(|err| anyhow::anyhow!("validator signing scheme check failed: {err}"))?;

    let admission_settings = config.admission_settings();
    let admission_context = run_preflight(&admission_settings, storage.as_ref())
        .map_err(|err| anyhow::anyhow!("admission preflight failed: {err}"))?;
    tracing::info!(
        network_id = %admission_context.network_id,
        genesis_hash = %admission_context.genesis_hash,
        manifest_digest = %admission_context.manifest_digest,
        manifest_version = ?admission_context.manifest_version,
        "admission preflight passed"
    );
    let key_registry = KeyRegistry::new();
    let mut ledger_obj = Ledger::new(storage.clone(), key_registry);
    ledger_obj.bootstrap_namespaces(config.namespaces.clone());
    if let Ok(activated) = ledger_obj.storage().namespace_rulesets() {
        ledger_obj.bootstrap_namespaces(activated);
    }
    let _ = ledger_obj.enable_wasm_execution(ExecutionConfig {
        allowed_module_classes: vec![
            "governance".into(),
            "policy-guard".into(),
            "deterministic-indexer".into(),
            "receipt-verifier".into(),
        ],
        ..Default::default()
    });
    let ledger = Arc::new(ledger_obj);
    backfill_included_entries(ledger.as_ref());
    // Validate commit proofs against configured validators (and the persisted
    // snapshot) even when no consensus engine runs, e.g. on observers.
    prime_key_registry(ledger.as_ref(), &config);

    let genesis_exists = storage.get_block(0)?.is_some();

    if genesis_exists {
        let genesis_block = storage
            .get_block(0)?
            .ok_or_else(|| anyhow::anyhow!("blockchain data exists but genesis block is missing"))?;
        let stored_mode = genesis_block
            .entries
            .first()
            .and_then(|entry| entry.payload.get("blockchain_mode"))
            .and_then(|v| v.as_str())
            .unwrap_or("governance_first");
        let current_mode = match config.blockchain_mode {
            BlockchainMode::GovernanceFirst => "governance_first",
            BlockchainMode::Permissionless => "permissionless",
        };
        if stored_mode != current_mode {
            return Err(anyhow::anyhow!(
                "blockchain_mode mismatch: chain was created as '{}' but config specifies '{}'. \
                 To change the mode, reset the blockchain by deleting the data directory and restarting from genesis.",
                stored_mode, current_mode
            ));
        }
    }

    if !genesis_exists {
        let genesis_entry = LedgerEntry {
            entry_id: Uuid::new_v4(),
            namespace: "genesis.declaration".to_string(),
            action: "DECLARE".to_string(),
            object_id: "genesis:0".to_string(),
            payload: json!({
                "message": "You don't fight corruption with anger. You defeat it with awareness. Be the Change!",
                "blockchain_mode": match config.blockchain_mode {
                    BlockchainMode::GovernanceFirst => "governance_first",
                    BlockchainMode::Permissionless => "permissionless",
                },
            }),
            author: "greenarmor".to_string(),
            signature: "genesis".to_string(),
            timestamp: chrono::Utc::now().timestamp(),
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
        };
        let genesis = Block {
            header: BlockHeader {
                height: 0,
                prev_hash: String::new(),
                entry_root: String::new(),
                proposer: "greenarmor".to_string(),
                timestamp: chrono::Utc::now().timestamp(),
                commit_proof: CommitProof {
                    aggregated_signature: "local-dev-finality".to_string(),
                    participant_ids: std::collections::BTreeSet::new(),
                    proof_scheme: None,
                },
            },
            entries: vec![genesis_entry],
        };
        storage.store_block(genesis)?;
        tracing::info!("genesis block stored: proposer=greenarmor mode={:?} msg=\"You don't fight corruption with anger. You defeat it with awareness. Be the Change!\" height=0", config.blockchain_mode);
        tracing::warn!(
            "minted a new genesis block; export it with `citizen-node export-genesis` \
             and set genesis_source on every other node that must join this chain"
        );
    }

    // Offline sync: import verified history from a local bundle so the node can
    // keep up even when the internet (or the whole network) is down.
    if config.offline_sync_enabled {
        match config.offline_sync_bundle.clone() {
            Some(bundle_path) => {
                import_offline_bundle(ledger.as_ref(), &bundle_path);
                if config.offline_sync_poll_interval_secs > 0 {
                    let ledger = Arc::clone(&ledger);
                    let poll = Duration::from_secs(config.offline_sync_poll_interval_secs);
                    tokio::spawn(async move {
                        let mut ticker = tokio::time::interval(poll);
                        ticker.tick().await;
                        loop {
                            ticker.tick().await;
                            import_offline_bundle(ledger.as_ref(), &bundle_path);
                        }
                    });
                }
            }
            None => tracing::warn!(
                "offline_sync_enabled is set but offline_sync_bundle is missing; \
                 nothing to import"
            ),
        }
    }

    let api_server = if let Some(minio_config) = config.offchain_minio_config() {
        ApiServer::with_edge_config_and_minio_store(
            ledger.clone(),
            config.api_edge_config(),
            minio_config,
        )
        .map_err(|err| anyhow::anyhow!("invalid MinIO off-chain object store config: {err}"))?
    } else {
        ApiServer::with_edge_config(ledger.clone(), config.api_edge_config())
    };
    let api_handle = api_server
        .serve(SocketAddr::from((Ipv4Addr::LOCALHOST, config.api_port)))
        .await;

    let consensus_task = if config.node_role == NodeRole::Validator {
        let keypair = config.load_or_generate_keypair()?;
        let hybrid_signer = config.load_hybrid_signing_key()?;
        let hybrid_public_key = hybrid_signer
            .as_ref()
            .map(|key| key.verifying_key().public_key_hex());
        let verifying_key_hex = verifying_key_to_string(keypair.verifying_key());
        tracing::info!("verifying_key" = %verifying_key_hex, "note" = "share this key for validator admission");
        let snapshot = config.build_admission_snapshot(
            &verifying_key_hex,
            hybrid_public_key.as_deref(),
            &admission_context,
        )?;
        let rotation = Duration::from_secs(config.network_key_rotation_secs);
        let admission_identity = config.handshake_identity(&admission_context);
        let admission = Arc::new(AdmissionControl::from_snapshot(
            snapshot.clone(),
            rotation,
            admission_identity,
        ));

        let use_quic = !config.peers.is_empty()
            || config.blockchain_mode == BlockchainMode::Permissionless;
        let network = if use_quic {
            let peers: HashMap<ValidatorId, SocketAddr> = config
                .peers
                .iter()
                .filter_map(|p| {
                    p.address
                        .parse()
                        .ok()
                        .map(|addr| (p.validator_id.clone(), addr))
                })
                .collect();
            let quic = QuicNetwork::new(
                config.bind_addr.unwrap_or(default_bind()),
                peers.clone(),
                admission,
                config.validator_id.clone(),
                verifying_key_hex,
                Some(keypair.signing_key()),
                config.load_hybrid_signing_key()?.map(std::sync::Arc::new),
                config.quic_tls_config(),
                config.transport,
            )
            .await?;
            tracing::info!(
                pq_tls = citizen_network::PQ_TLS_ENABLED,
                transport = ?config.transport,
                "peer transport ready (QUIC/UDP, TLS/TCP, DERP-style LAN fallback)"
            );

            if !config.observers.is_empty() {
                let observers: HashMap<ValidatorId, String> = config
                    .observers
                    .iter()
                    .map(|entry| (entry.validator_id.clone(), entry.public_key.clone()))
                    .collect();
                tracing::info!(
                    count = observers.len(),
                    "registering read-only observers (no vote weight)"
                );
                quic.update_observer_allowlist(observers).await;
            }

            if config.blockchain_mode == BlockchainMode::Permissionless
                && !config.bootstrap_nodes.is_empty()
            {
                tracing::info!(
                    bootstrap_count = config.bootstrap_nodes.len(),
                    "permissionless mode: discovering peers via bootstrap nodes"
                );
                quic.discover_bootstrap(&config.bootstrap_nodes).await;
            }

            Arc::new(NodeNetwork::Quic(quic))
        } else {
            Arc::new(NodeNetwork::Mock(MockNetwork::new(NetworkLatency {
                min_ms: 20,
                max_ms: 80,
                jitter_ms: 20,
                packet_loss: 0.0,
            })))
        };

        if let Some(settings) = config.checkpoint_anchor_settings()? {
            let poll_secs = (config.block_time_millis.saturating_mul(5) / 1000).max(5);
            tracing::info!(
                namespace = %settings.namespace,
                interval_blocks = settings.interval_blocks,
                "checkpoint anchor emitter enabled"
            );
            spawn_checkpoint_anchor_task(
                Arc::clone(&ledger),
                settings,
                Duration::from_secs(poll_secs),
            );
        }

        let mut consensus = ConsensusEngine::new(
            config.validator_id.clone(),
            keypair,
            ConsensusConfig {
                block_time_millis: config.block_time_millis,
                max_entries_per_block: 1024,
                max_pending_gossiped_entries: config.max_pending_gossiped_entries,
                quorum_bps: config.quorum_bps,
                epoch_length_blocks: config.epoch_length_blocks,
                heartbeat_interval_millis: config.heartbeat_interval_millis,
                liveness_missed_prevote_threshold: config.liveness_missed_prevote_threshold,
            },
            network,
            ledger,
            snapshot,
        )?;
        if let Some(hybrid_signer) = hybrid_signer {
            consensus = consensus.with_hybrid_signer(hybrid_signer);
        }
        let consensus = Arc::new(consensus);

        Some(tokio::spawn(async move {
            if let Err(err) = consensus.run().await {
                tracing::error!(?err, "consensus error");
            }
        }))
    } else {
        let observer_network_task = if !config.peers.is_empty() {
            // An observer is a read-only replica: it signs its own handshakes
            // with a real key, but it is never added to the validator set.
            let observer_keypair = config.load_or_generate_keypair()?;
            let observer_public_key = verifying_key_to_string(observer_keypair.verifying_key());
            tracing::info!(
                observer_public_key = %observer_public_key,
                "observer identity (share this key with validators so they allowlist you)"
            );
            let validators: HashMap<ValidatorId, String> = config
                .validators
                .iter()
                .map(|entry| (entry.validator_id.clone(), entry.public_key.clone()))
                .collect();
            let rotation = Duration::from_secs(config.network_key_rotation_secs);
            let admission_identity = config.handshake_identity(&admission_context);
            let admission = Arc::new(AdmissionControl::new_with_allowlist(
                validators,
                rotation,
                admission_identity,
            ));
            let peers = config
                .peers
                .iter()
                .filter_map(|p| {
                    p.address
                        .parse()
                        .ok()
                        .map(|addr| (p.validator_id.clone(), addr))
                })
                .collect();
            let network = Arc::new(NodeNetwork::Quic(
                QuicNetwork::new(
                    config.bind_addr.unwrap_or(default_bind()),
                    peers,
                    admission,
                    config.validator_id.clone(),
                    observer_public_key,
                    Some(observer_keypair.signing_key()),
                    config.load_hybrid_signing_key()?.map(std::sync::Arc::new),
                    config.quic_tls_config(),
                    config.transport,
                )
                .await?,
            ));
            let peer_ids: Vec<ValidatorId> = config
                .peers
                .iter()
                .map(|p| p.validator_id.clone())
                .collect();
            let syncer = Arc::new(BlockSyncer::new(
                config.validator_id.clone(),
                network,
                Arc::clone(&ledger),
                peer_ids,
                Duration::from_millis(config.heartbeat_interval_millis.max(100)),
            ));
            Some(tokio::spawn(async move {
                if let Err(err) = syncer.run().await {
                    tracing::error!(?err, "observer chain sync error");
                }
            }))
        } else {
            None
        };
        tracing::info!(
            "mode" = "observer",
            "msg" = "consensus disabled; read-only API profile active"
        );
        observer_network_task
    };

    tracing::info!("msg" = "node running", "api_port" = config.api_port);

    signal::ctrl_c()
        .await
        .context("failed to listen for shutdown signal")?;
    tracing::info!("msg" = "shutdown signal received");

    if let Some(task) = consensus_task {
        task.abort();
    }
    api_handle.abort();

    Ok(())
}

fn import_offline_bundle(ledger: &Ledger<RocksDbStorage>, path: &Path) {
    if !path.exists() {
        return;
    }
    match offline_sync::import_bundle(ledger, path) {
        Ok(summary) if summary.blocks > 0 => tracing::info!(
            path = %path.display(),
            applied = summary.blocks,
            local_height = summary.local_height,
            "offline sync: imported blocks from bundle"
        ),
        Ok(_) => {}
        Err(err) => tracing::warn!(
            path = %path.display(),
            ?err,
            "offline sync: bundle import failed"
        ),
    }
}

/// Older chains have no entry-inclusion index. Build it once from the committed
/// blocks so a restart does not re-propose entries that are already on chain.
fn backfill_included_entries(ledger: &Ledger<RocksDbStorage>) {
    let latest_height = match ledger.storage().latest_height() {
        Ok(height) => height,
        Err(_) => return,
    };
    if latest_height == 0 {
        return;
    }
    match ledger.storage().has_included_entries() {
        Ok(true) => return,
        Ok(false) => {}
        Err(err) => {
            tracing::warn!(?err, "cannot read entry inclusion index, skipping backfill");
            return;
        }
    }

    let started = std::time::Instant::now();
    let mut marked = 0u64;
    for height in 0..=latest_height {
        let Ok(Some(block)) = ledger.storage().get_block(height) else {
            continue;
        };
        for entry in &block.entries {
            if ledger
                .storage()
                .mark_entry_included(&entry.entry_id.to_string())
                .is_ok()
            {
                marked += 1;
            }
        }
    }
    tracing::info!(
        entries = marked,
        latest_height,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "backfilled entry inclusion index"
    );
}

fn open_local_storage(config: &NodeConfig) -> anyhow::Result<Arc<RocksDbStorage>> {
    let storage_path = config
        .data_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("data"));
    Ok(Arc::new(RocksDbStorage::open(storage_path)?))
}

fn build_local_ledger(
    storage: Arc<RocksDbStorage>,
    config: &NodeConfig,
) -> Arc<Ledger<RocksDbStorage>> {
    let ledger = Ledger::new(storage, KeyRegistry::new());
    ledger.bootstrap_namespaces(config.namespaces.clone());
    if let Ok(activated) = ledger.storage().namespace_rulesets() {
        ledger.bootstrap_namespaces(activated);
    }
    prime_key_registry(&ledger, config);
    Arc::new(ledger)
}

/// Load everything needed to verify commit proofs without a running consensus
/// engine: configured validator keys plus the persisted validator-set snapshot.

#[derive(Clone)]
struct CheckpointAnchorSettings {
    namespace: String,
    interval_blocks: u64,
    signing_key_hex: String,
    validator_id: ValidatorId,
    validator_keypair: ValidatorKeypair,
}

impl NodeConfig {
    /// Commit proofs are aggregated per scheme: hybrid validators sign the
    /// commit domain and classical validators sign the raw block hash. A mixed
    /// validator set cannot assemble either proof, so refuse to start before a
    /// deployment stalls instead of discovering it at the first block.
    fn validate_signing_scheme_consistency(&self) -> Result<(), ProtocolError> {
        let self_hybrid = self.signing_scheme.as_deref() == Some("hybrid-ed25519-mldsa65");
        let mut offenders = Vec::new();
        for validator in &self.validators {
            let peer_hybrid = validator.hybrid_public_key.is_some();
            if peer_hybrid != self_hybrid {
                offenders.push(format!(
                    "{} is {} but this node is {}",
                    validator.validator_id,
                    if peer_hybrid { "hybrid" } else { "ed25519" },
                    if self_hybrid { "hybrid" } else { "ed25519" }
                ));
            }
        }
        if offenders.is_empty() {
            return Ok(());
        }
        Err(ProtocolError::ConsensusViolation(format!(
            "validator signing schemes must match until mixed quorums are supported: {}",
            offenders.join(", ")
        )))
    }

    fn checkpoint_anchor_settings(&self) -> Result<Option<CheckpointAnchorSettings>, ProtocolError> {
        let Some(config) = &self.checkpoint_anchor else {
            return Ok(None);
        };
        if config.signing_key_hex.trim().is_empty() {
            return Err(ProtocolError::crypto(
                "checkpoint_anchor.signing_key_hex must not be empty",
            ));
        }
        // Derive once at startup so a bad seed fails fast instead of on the
        // first anchor interval.
        citizen_pqsign::SlhDsaSigningKey::from_seed_hex(&config.signing_key_hex).map_err(
            |err| ProtocolError::crypto(format!("invalid checkpoint anchor key: {err}")),
        )?;
        if config.interval_blocks == 0 {
            return Err(ProtocolError::crypto(
                "checkpoint_anchor.interval_blocks must be greater than zero",
            ));
        }
        Ok(Some(CheckpointAnchorSettings {
            namespace: config.namespace.clone(),
            interval_blocks: config.interval_blocks,
            signing_key_hex: config.signing_key_hex.clone(),
            validator_id: self.validator_id.clone(),
            validator_keypair: self.load_or_generate_keypair()?,
        }))
    }
}

/// Emits one ANCHOR_CHECKPOINT entry when the chain tip has advanced by at
/// least `interval_blocks` past the last anchor in the namespace. Returns
/// whether an anchor was written.
fn emit_checkpoint_anchor<S: LedgerStorage + 'static>(
    ledger: &Ledger<S>,
    settings: &CheckpointAnchorSettings,
) -> Result<bool, ProtocolError> {
    let latest_height = ledger.storage().latest_height()?;
    if latest_height == 0 {
        return Ok(false);
    }

    let namespace_entries = ledger.storage().namespace_entries(&settings.namespace)?;
    let last_anchor = namespace_entries
        .iter()
        .filter(|entry| entry.action == "ANCHOR_CHECKPOINT")
        .filter_map(|entry| entry.payload.get("height").and_then(serde_json::Value::as_u64))
        .max();
    if let Some(last) = last_anchor {
        if latest_height < last.saturating_add(settings.interval_blocks) {
            return Ok(false);
        }
    }

    let block = ledger
        .storage()
        .get_block(latest_height)?
        .ok_or_else(|| {
            ProtocolError::storage(format!("missing block at anchored height {latest_height}"))
        })?;
    let block_hash = hash_block_header(&block.header);

    let anchor_key = citizen_pqsign::SlhDsaSigningKey::from_seed_hex(&settings.signing_key_hex)
        .map_err(|err| ProtocolError::crypto(format!("invalid checkpoint anchor key: {err}")))?;
    let anchor_public_key = anchor_key.verifying_key().public_key_hex();
    let anchor_signature = citizen_pqsign::sign_slhdsa(
        &anchor_key,
        citizen_pqsign::SLH_DSA_SIGNING_DOMAIN,
        citizen_pqsign::checkpoint_anchor_message(latest_height, &block_hash).as_bytes(),
    );

    let mut entry = LedgerEntry {
        entry_id: Uuid::new_v4(),
        namespace: settings.namespace.clone(),
        action: "ANCHOR_CHECKPOINT".to_string(),
        object_id: format!("anchor-{latest_height}"),
        payload: json!({
            "height": latest_height,
            "block_hash": block_hash,
            "anchor_public_key": anchor_public_key,
            "anchor_signature": anchor_signature,
        }),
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
        author: settings.validator_id.clone(),
        signature: String::new(),
        timestamp: Utc::now().timestamp(),
    };
    let message = entry_signing_message(&entry);
    let signature = sign_message(&settings.validator_keypair, message.as_bytes());
    entry.signature = format!("ed25519:{}", hex::encode(signature.to_bytes()));

    ledger.apply_entry(entry)?;
    tracing::info!(
        height = latest_height,
        namespace = %settings.namespace,
        "checkpoint anchor committed"
    );
    Ok(true)
}

fn spawn_checkpoint_anchor_task<S: LedgerStorage + 'static>(
    ledger: Arc<Ledger<S>>,
    settings: CheckpointAnchorSettings,
    poll_interval: Duration,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(poll_interval).await;
            match emit_checkpoint_anchor(ledger.as_ref(), &settings) {
                Ok(true) => {}
                Ok(false) => {}
                Err(err) => tracing::warn!(?err, "checkpoint anchor emission failed"),
            }
        }
    });
}

fn prime_key_registry(ledger: &Ledger<RocksDbStorage>, config: &NodeConfig) {
    for validator in &config.validators {
        if let Err(err) = ledger
            .register_validator_key(validator.validator_id.clone(), &validator.public_key)
        {
            tracing::warn!(
                validator_id = %validator.validator_id,
                ?err,
                "offline sync: ignoring unusable configured validator key"
            );
        }
        if let Some(hybrid_public_key) = &validator.hybrid_public_key {
            if let Err(err) = ledger.register_hybrid_validator_key(
                validator.validator_id.clone(),
                hybrid_public_key,
            ) {
                tracing::warn!(
                    validator_id = %validator.validator_id,
                    ?err,
                    "offline sync: ignoring unusable configured hybrid validator key"
                );
            }
        }
    }
    match ledger.storage().latest_validator_set() {
        Ok(Some(snapshot)) => {
            if let Err(err) = ledger.update_validator_set(snapshot) {
                tracing::warn!(?err, "offline sync: failed to load persisted validator set");
            }
        }
        Ok(None) => {}
        Err(err) => tracing::warn!(?err, "offline sync: failed to read validator set"),
    }
}

fn run_export_blocks(
    config_path: PathBuf,
    from_height: u64,
    to_height: u64,
    output: PathBuf,
) -> anyhow::Result<()> {
    let config = NodeConfig::load(&config_path).unwrap_or_default();
    let storage = open_local_storage(&config)?;
    let result = offline_sync::export_bundle(
        storage.as_ref(),
        &config.network_id,
        from_height,
        to_height,
        &output,
    )
    .map_err(|err| anyhow::anyhow!("export failed: {err}"))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn run_import_blocks(config_path: PathBuf, input: PathBuf) -> anyhow::Result<()> {
    let config = NodeConfig::load(&config_path).unwrap_or_default();
    let storage = open_local_storage(&config)?;
    let ledger = build_local_ledger(storage, &config);
    let result = offline_sync::import_bundle(ledger.as_ref(), &input)
        .map_err(|err| anyhow::anyhow!("import failed: {err}"))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn run_export_genesis(config_path: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    let config = NodeConfig::load(&config_path).unwrap_or_default();
    let storage = open_local_storage(&config)?;
    let result = genesis::export_genesis(storage.as_ref(), &config.network_id, &output)
        .map_err(|err| anyhow::anyhow!("export-genesis failed: {err}"))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum CliDirective {
    Run {
        config_path: PathBuf,
    },
    ExportBlocks {
        config_path: PathBuf,
        from_height: u64,
        to_height: u64,
        output: PathBuf,
    },
    ImportBlocks {
        config_path: PathBuf,
        input: PathBuf,
    },
    ExportGenesis {
        config_path: PathBuf,
        output: PathBuf,
    },
    Invalid(String),
    PrintHelp,
    PrintVersion,
}

fn parse_cli_args<I>(args: I) -> CliDirective
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let _ = args.next();
    let first = match args.next() {
        Some(first) => first,
        None => {
            return CliDirective::Run {
                config_path: PathBuf::from("node.toml"),
            }
        }
    };
    match first.as_str() {
        "-h" | "--help" | "help" => CliDirective::PrintHelp,
        "-V" | "--version" | "version" => CliDirective::PrintVersion,
        "export-blocks" => match parse_export_args(args.collect()) {
            Ok(directive) => directive,
            Err(message) => CliDirective::Invalid(message),
        },
        "import-blocks" => match parse_import_args(args.collect()) {
            Ok(directive) => directive,
            Err(message) => CliDirective::Invalid(message),
        },
        "export-genesis" => match parse_export_genesis_args(args.collect()) {
            Ok(directive) => directive,
            Err(message) => CliDirective::Invalid(message),
        },
        config_path => CliDirective::Run {
            config_path: PathBuf::from(config_path),
        },
    }
}

fn take_flag_value(rest: &[String], index: usize, flag: &str) -> Result<String, String> {
    rest.get(index + 1)
        .cloned()
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_export_args(rest: Vec<String>) -> Result<CliDirective, String> {
    let mut config_path = PathBuf::from("node.toml");
    let mut from_height = 1u64;
    let mut to_height: Option<u64> = None;
    let mut output: Option<PathBuf> = None;

    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        match flag {
            "--config" | "--node-config" => {
                config_path = PathBuf::from(take_flag_value(&rest, index, flag)?);
                index += 2;
            }
            "--from" => {
                let value = take_flag_value(&rest, index, flag)?;
                from_height = value
                    .parse()
                    .map_err(|_| format!("invalid --from value '{value}'"))?;
                index += 2;
            }
            "--to" => {
                let value = take_flag_value(&rest, index, flag)?;
                to_height = Some(
                    value
                        .parse()
                        .map_err(|_| format!("invalid --to value '{value}'"))?,
                );
                index += 2;
            }
            "--out" | "--output" => {
                output = Some(PathBuf::from(take_flag_value(&rest, index, flag)?));
                index += 2;
            }
            positional if !positional.starts_with("--") => {
                config_path = PathBuf::from(positional);
                index += 1;
            }
            other => return Err(format!("unknown export-blocks option '{other}'")),
        }
    }

    let to_height = to_height.ok_or_else(|| "export-blocks requires --to".to_string())?;
    let output = output.ok_or_else(|| "export-blocks requires --out".to_string())?;
    Ok(CliDirective::ExportBlocks {
        config_path,
        from_height,
        to_height,
        output,
    })
}

fn parse_import_args(rest: Vec<String>) -> Result<CliDirective, String> {
    let mut config_path = PathBuf::from("node.toml");
    let mut input: Option<PathBuf> = None;

    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        match flag {
            "--config" | "--node-config" => {
                config_path = PathBuf::from(take_flag_value(&rest, index, flag)?);
                index += 2;
            }
            "--in" | "--input" => {
                input = Some(PathBuf::from(take_flag_value(&rest, index, flag)?));
                index += 2;
            }
            positional if !positional.starts_with("--") => {
                config_path = PathBuf::from(positional);
                index += 1;
            }
            other => return Err(format!("unknown import-blocks option '{other}'")),
        }
    }

    let input = input.ok_or_else(|| "import-blocks requires --in".to_string())?;
    Ok(CliDirective::ImportBlocks { config_path, input })
}

fn parse_export_genesis_args(rest: Vec<String>) -> Result<CliDirective, String> {
    let mut config_path = PathBuf::from("node.toml");
    let mut output: Option<PathBuf> = None;

    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        match flag {
            "--config" | "--node-config" => {
                config_path = PathBuf::from(take_flag_value(&rest, index, flag)?);
                index += 2;
            }
            "--out" | "--output" => {
                output = Some(PathBuf::from(take_flag_value(&rest, index, flag)?));
                index += 2;
            }
            positional if !positional.starts_with("--") => {
                config_path = PathBuf::from(positional);
                index += 1;
            }
            other => return Err(format!("unknown export-genesis option '{other}'")),
        }
    }

    let output = output.ok_or_else(|| "export-genesis requires --out".to_string())?;
    Ok(CliDirective::ExportGenesis {
        config_path,
        output,
    })
}

fn print_help() {
    println!(
        "citizen-node {version}\n\
Usage:\n\
  citizen-node [CONFIG_PATH]\n\
  citizen-node export-genesis [CONFIG_PATH] --out PATH\n\
  citizen-node export-blocks [CONFIG_PATH] --to HEIGHT [--from HEIGHT] --out PATH\n\
  citizen-node import-blocks [CONFIG_PATH] --in PATH\n\
\n\
Starts a CITIZEN node using CONFIG_PATH (default: node.toml).\n\
\n\
export-genesis writes the chain root so other nodes can join the same chain.\n\
export-blocks writes a verifiable block bundle that can be carried offline.\n\
import-blocks applies such a bundle to the local chain without any network.\n\
\n\
Options:\n\
  -h, --help       Show this help message\n\
  -V, --version    Show version",
        version = env!("CARGO_PKG_VERSION")
    );
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct NodeConfig {
    #[serde(default)]
    node_role: NodeRole,
    validator_id: ValidatorId,
    #[serde(default = "default_quorum")]
    quorum_bps: u32,
    #[serde(default = "default_block_time")]
    block_time_millis: u64,
    #[serde(default = "default_epoch_length")]
    epoch_length_blocks: u64,
    #[serde(default = "default_heartbeat_interval")]
    heartbeat_interval_millis: u64,
    #[serde(default = "default_liveness_threshold")]
    liveness_missed_prevote_threshold: u64,
    #[serde(default)]
    signing_key_hex: Option<String>,
    #[serde(default)]
    signing_scheme: Option<String>,
    #[serde(default)]
    mldsa_signing_key_hex: Option<String>,
    #[serde(default = "default_api_port")]
    api_port: u16,
    #[serde(default)]
    api_auth_required: bool,
    #[serde(default)]
    api_require_builder_credit_for_all_writes: bool,
    #[serde(default)]
    api_local_finalize_mode: bool,
    #[serde(default = "default_mempool_cap")]
    max_pending_gossiped_entries: usize,
    #[serde(default)]
    blockchain_mode: BlockchainMode,
    #[serde(default = "default_api_write_rpm")]
    api_max_write_requests_per_minute: usize,
    #[serde(default)]
    api_clients: Vec<ApiClientConfig>,
    #[serde(default)]
    namespace_rate_limits: HashMap<String, usize>,
    #[serde(default)]
    writer_rate_limits: HashMap<String, usize>,
    #[serde(default = "default_writer_rate_limit")]
    default_writer_rate_limit_per_minute: usize,
    #[serde(default)]
    namespace_max_entry_bytes: HashMap<String, usize>,
    #[serde(default)]
    api_offchain_encrypted_files_v1_enabled: bool,
    #[serde(default)]
    api_offchain_minio: Option<ApiOffchainMinioConfig>,
    #[serde(default)]
    data_dir: Option<PathBuf>,
    #[serde(default)]
    bind_addr: Option<SocketAddr>,
    /// How peers are dialled: `auto` (QUIC then TCP fallback), `quic`, or
    /// `tcp`. Inbound connections are accepted on both transports.
    #[serde(default)]
    transport: citizen_network::TransportMode,
    #[serde(default = "default_namespaces")]
    namespaces: Vec<NamespaceRuleset>,
    #[serde(default)]
    validators: Vec<ConfigValidator>,
    #[serde(default)]
    observers: Vec<ConfigValidator>,
    #[serde(default)]
    peers: Vec<PeerConfig>,
    #[serde(default)]
    bootstrap_nodes: Vec<SocketAddr>,
    #[serde(default = "default_rotation_secs")]
    network_key_rotation_secs: u64,
    #[serde(default = "default_network_id")]
    network_id: String,
    #[serde(default)]
    quic_tls: Option<QuicTlsPaths>,
    #[serde(default)]
    manifest_path: Option<PathBuf>,
    #[serde(default = "default_manifest_enforce")]
    manifest_enforce: bool,
    #[serde(default)]
    startup_secret: Option<String>,
    #[serde(default)]
    expected_genesis_hash: Option<String>,
    #[serde(default)]
    genesis_source: Option<PathBuf>,
    #[serde(default)]
    offline_sync_enabled: bool,
    #[serde(default)]
    offline_sync_bundle: Option<PathBuf>,
    #[serde(default = "default_offline_sync_poll_secs")]
    offline_sync_poll_interval_secs: u64,
    #[serde(default)]
    checkpoint_anchor: Option<CheckpointAnchorConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CheckpointAnchorConfig {
    #[serde(default = "default_checkpoint_anchor_namespace")]
    namespace: String,
    /// 48-byte SLH-DSA-128s seed hex (`--scheme slhdsa-128s` keygen output).
    signing_key_hex: String,
    #[serde(default = "default_checkpoint_anchor_interval_blocks")]
    interval_blocks: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ConfigValidator {
    validator_id: ValidatorId,
    public_key: String,
    #[serde(default)]
    hybrid_public_key: Option<String>,
    #[serde(default)]
    anchors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PeerConfig {
    validator_id: ValidatorId,
    address: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApiOffchainMinioConfig {
    endpoint: String,
    bucket: String,
    access_key: String,
    secret_key: String,
    #[serde(default = "default_true")]
    use_tls: bool,
    #[serde(default = "default_true")]
    path_style: bool,
    #[serde(default = "default_minio_key_prefix")]
    key_prefix: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct QuicTlsPaths {
    ca_cert_path: PathBuf,
    cert_chain_path: PathBuf,
    private_key_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApiClientConfig {
    api_key: String,
    #[serde(default)]
    scopes: Vec<String>,
}

impl NodeConfig {
    fn api_edge_config(&self) -> ApiEdgeConfig {
        let clients = self
            .api_clients
            .iter()
            .map(|client| {
                (
                    client.api_key.clone(),
                    ApiClientProfile::with_scopes(client.scopes.clone()),
                )
            })
            .collect();
        let (auth_required, require_builder_credit) = match self.blockchain_mode {
            BlockchainMode::GovernanceFirst => (self.api_auth_required, self.api_require_builder_credit_for_all_writes),
            BlockchainMode::Permissionless => (false, false),
        };
        ApiEdgeConfig {
            write_enabled: self.node_role != NodeRole::Observer,
            auth_required,
            max_write_requests_per_minute: self.api_max_write_requests_per_minute,
            namespace_rate_limits: self.namespace_rate_limits.clone(),
            writer_rate_limits: self.writer_rate_limits.clone(),
            default_writer_rate_limit_per_minute: self.default_writer_rate_limit_per_minute,
            namespace_max_entry_bytes: self.namespace_max_entry_bytes.clone(),
            max_pending_entries: self.max_pending_gossiped_entries,
            offchain_encrypted_files_v1_enabled: self.api_offchain_encrypted_files_v1_enabled,
            enforce_manifest_payload_binding: false,
            require_builder_credit_for_all_writes: require_builder_credit,
            blockchain_mode: self.blockchain_mode.clone(),
            local_finalize_enabled: self.api_local_finalize_mode,
            clients,
        }
    }

    fn offchain_minio_config(&self) -> Option<MinioOffchainObjectStoreConfig> {
        self.api_offchain_minio
            .as_ref()
            .map(|cfg| MinioOffchainObjectStoreConfig {
                endpoint: cfg.endpoint.clone(),
                bucket: cfg.bucket.clone(),
                access_key: cfg.access_key.clone(),
                secret_key: cfg.secret_key.clone(),
                use_tls: cfg.use_tls,
                path_style: cfg.path_style,
                key_prefix: cfg.key_prefix.clone(),
            })
    }

    fn admission_settings(&self) -> AdmissionSettings {
        AdmissionSettings {
            network_id: self.network_id.clone(),
            manifest_path: self.manifest_path.clone(),
            manifest_enforce: self.manifest_enforce,
            startup_secret: self.startup_secret.clone(),
            expected_genesis_hash: self.expected_genesis_hash.clone(),
        }
    }

    fn quic_tls_config(&self) -> Option<QuicTlsConfig> {
        self.quic_tls.as_ref().map(|paths| QuicTlsConfig {
            cert_chain_path: paths.cert_chain_path.clone(),
            private_key_path: paths.private_key_path.clone(),
            ca_cert_path: paths.ca_cert_path.clone(),
        })
    }

    fn handshake_identity(&self, context: &AdmissionContext) -> HandshakeIdentity {
        HandshakeIdentity {
            network_id: context.network_id.clone(),
            genesis_hash: context.genesis_hash.clone(),
            manifest_digest: context.manifest_digest.clone(),
            startup_secret: self.startup_secret.clone(),
            max_clock_skew: Duration::from_secs(30),
        }
    }

    fn load(path: &PathBuf) -> Option<Self> {
        let contents = fs::read_to_string(path).ok()?;
        toml::from_str(&contents).ok()
    }

    fn load_or_generate_keypair(&self) -> Result<ValidatorKeypair, ProtocolError> {
        if let Some(hex_secret) = &self.signing_key_hex {
            let bytes = hex::decode(hex_secret)
                .map_err(|err| ProtocolError::crypto(format!("invalid signing key hex: {err}")))?;
            return ValidatorKeypair::from_secret_bytes(self.validator_id.clone(), &bytes);
        }

        // No key configured: persist a generated key so the validator keeps the
        // same identity across restarts. Rotating it silently would invalidate
        // every commit proof already signed and stored by peers.
        let key_path = self
            .data_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("data"))
            .join("signing-key.hex");
        if let Ok(existing) = fs::read_to_string(&key_path) {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                let bytes = hex::decode(trimmed).map_err(|err| {
                    ProtocolError::crypto(format!(
                        "invalid persisted signing key at {}: {err}",
                        key_path.display()
                    ))
                })?;
                return ValidatorKeypair::from_secret_bytes(self.validator_id.clone(), &bytes);
            }
        }

        let keypair = ValidatorKeypair::generate(self.validator_id.clone());
        if let Some(parent) = key_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let secret_hex = hex::encode(keypair.signing_key().to_bytes());
        match fs::write(&key_path, &secret_hex) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(
                        &key_path,
                        fs::Permissions::from_mode(0o600),
                    );
                }
                tracing::warn!(
                    path = %key_path.display(),
                    "generated and persisted a validator signing key; set signing_key_hex for production deployments"
                );
            }
            Err(err) => tracing::warn!(
                path = %key_path.display(),
                ?err,
                "failed to persist signing key, identity will change on restart"
            ),
        }
        Ok(keypair)
    }

    fn load_hybrid_signing_key(&self) -> Result<Option<citizen_pqsign::HybridSigningKey>, ProtocolError> {
        let scheme = self.signing_scheme.as_deref().unwrap_or("ed25519");
        if scheme == "ed25519" {
            return Ok(None);
        }
        if scheme != citizen_pqsign::HYBRID_SIGNATURE_SCHEME_LABEL {
            return Err(ProtocolError::crypto(format!(
                "unsupported signing_scheme '{scheme}'"
            )));
        }
        let ed25519_seed = self.signing_key_hex.as_deref().ok_or_else(|| {
            ProtocolError::crypto(
                "hybrid signing_scheme requires signing_key_hex".to_string(),
            )
        })?;
        let mldsa_seed = self.mldsa_signing_key_hex.as_deref().ok_or_else(|| {
            ProtocolError::crypto(
                "hybrid signing_scheme requires mldsa_signing_key_hex".to_string(),
            )
        })?;
        citizen_pqsign::HybridSigningKey::from_seeds(ed25519_seed, mldsa_seed)
            .map(Some)
            .map_err(|err| ProtocolError::crypto(format!("invalid hybrid signing key: {err}")))
    }

    fn build_validator_set(
        &self,
        self_public_key: &str,
        self_hybrid_public_key: Option<&str>,
    ) -> ValidatorSetSnapshot {
        let mut validators: BTreeMap<ValidatorId, ValidatorMetadata> = BTreeMap::new();
        for config in &self.validators {
            validators.insert(
                config.validator_id.clone(),
                ValidatorMetadata {
                    validator_id: config.validator_id.clone(),
                    public_key: config.public_key.clone(),
                    anchors: config.anchors.clone(),
                    joined_at: Utc::now(),
                    status: ValidatorStatus::Active,
                    performance: ValidatorPerformance {
                        uptime_bps: 10_000,
                        missed_prevotes: 0,
                    },
                    hybrid_public_key: config.hybrid_public_key.clone(),
                },
            );
        }
        validators.insert(
            self.validator_id.clone(),
            ValidatorMetadata {
                validator_id: self.validator_id.clone(),
                public_key: self_public_key.to_string(),
                anchors: vec!["self-configured".into()],
                joined_at: Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key: self_hybrid_public_key.map(str::to_string),
            },
        );
        for metadata in validators.values_mut() {
            metadata.status = ValidatorStatus::Active;
        }
        ValidatorSetSnapshot {
            height: 0,
            validators,
            quorum_bps: self.quorum_bps,
            epoch_state: EpochState {
                epoch: 0,
                epoch_length_blocks: self.epoch_length_blocks,
                pending_replacements: Vec::new(),
                manifest_digest: "manifest-not-enforced".into(),
                last_seed: "genesis".into(),
            },
        }
    }

    fn build_admission_snapshot(
        &self,
        self_public_key: &str,
        self_hybrid_public_key: Option<&str>,
        admission_context: &AdmissionContext,
    ) -> anyhow::Result<ValidatorSetSnapshot> {
        if admission_context.validator_allowlist.is_empty() {
            return Ok(self.build_validator_set(self_public_key, self_hybrid_public_key));
        }

        let Some(allowlisted_public_key) = admission_context
            .validator_allowlist
            .get(&self.validator_id)
        else {
            anyhow::bail!(
                "local validator_id is not present in signed manifest allowlist: {}",
                self.validator_id
            );
        };
        if allowlisted_public_key != self_public_key {
            anyhow::bail!(
                "local public key does not match signed manifest allowlist for {}",
                self.validator_id
            );
        }

        let mut validators: BTreeMap<_, _> = admission_context
            .validator_allowlist
            .iter()
            .map(|(validator_id, public_key)| {
                (
                    validator_id.clone(),
                    ValidatorMetadata {
                        validator_id: validator_id.clone(),
                        public_key: public_key.clone(),
                        anchors: vec!["manifest-allowlist".to_string()],
                        joined_at: Utc::now(),
                        status: ValidatorStatus::Active,
                        performance: ValidatorPerformance {
                            uptime_bps: 10_000,
                            missed_prevotes: 0,
                        },
                        hybrid_public_key: None,
                    },
                )
            })
            .collect();
        if let Some(hybrid_public_key) = self_hybrid_public_key {
            if let Some(metadata) = validators.get_mut(&self.validator_id) {
                metadata.hybrid_public_key = Some(hybrid_public_key.to_string());
            }
        }
        for config in &self.validators {
            if let Some(metadata) = validators.get_mut(&config.validator_id) {
                if metadata.hybrid_public_key.is_none() {
                    metadata.hybrid_public_key = config.hybrid_public_key.clone();
                }
            }
        }

        Ok(ValidatorSetSnapshot {
            height: 0,
            validators,
            quorum_bps: self.quorum_bps,
            epoch_state: EpochState {
                epoch: 0,
                epoch_length_blocks: self.epoch_length_blocks,
                pending_replacements: Vec::new(),
                manifest_digest: admission_context.manifest_digest.clone(),
                last_seed: admission_context.manifest_digest.clone(),
            },
        })
    }
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            node_role: NodeRole::default(),
            validator_id: "validator.local".into(),
            quorum_bps: default_quorum(),
            block_time_millis: default_block_time(),
            epoch_length_blocks: default_epoch_length(),
            heartbeat_interval_millis: default_heartbeat_interval(),
            liveness_missed_prevote_threshold: default_liveness_threshold(),
            signing_key_hex: None,
            signing_scheme: None,
            mldsa_signing_key_hex: None,
            api_port: default_api_port(),
            api_auth_required: false,
            api_require_builder_credit_for_all_writes: false,
            api_local_finalize_mode: false,
            max_pending_gossiped_entries: default_mempool_cap(),
            blockchain_mode: BlockchainMode::default(),
            api_max_write_requests_per_minute: default_api_write_rpm(),
            api_clients: Vec::new(),
            namespace_rate_limits: HashMap::new(),
            writer_rate_limits: HashMap::new(),
            default_writer_rate_limit_per_minute: default_writer_rate_limit(),
            namespace_max_entry_bytes: HashMap::new(),
            api_offchain_encrypted_files_v1_enabled: false,
            api_offchain_minio: None,
            data_dir: Some(PathBuf::from("data")),
            bind_addr: Some(default_bind()),
            transport: citizen_network::TransportMode::default(),
            namespaces: default_namespaces(),
            validators: Vec::new(),
            observers: Vec::new(),
            peers: Vec::new(),
            bootstrap_nodes: Vec::new(),
            network_key_rotation_secs: default_rotation_secs(),
            network_id: default_network_id(),
            quic_tls: None,
            manifest_path: None,
            manifest_enforce: default_manifest_enforce(),
            startup_secret: None,
            expected_genesis_hash: None,
            genesis_source: None,
            offline_sync_enabled: false,
            offline_sync_bundle: None,
            offline_sync_poll_interval_secs: default_offline_sync_poll_secs(),
            checkpoint_anchor: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum NodeRole {
    #[default]
    Validator,
    Observer,
}

fn default_quorum() -> u32 {
    6_667
}

fn default_block_time() -> u64 {
    1_000
}

fn default_epoch_length() -> u64 {
    100
}

fn default_heartbeat_interval() -> u64 {
    500
}

fn default_liveness_threshold() -> u64 {
    3
}

fn default_api_write_rpm() -> usize {
    120
}

fn default_mempool_cap() -> usize {
    10_000
}

fn default_writer_rate_limit() -> usize {
    30
}

fn default_true() -> bool {
    true
}

fn default_minio_key_prefix() -> String {
    "citizen/offchain-encrypted-files/v1".to_string()
}

fn default_api_port() -> u16 {
    8080
}

fn default_checkpoint_anchor_namespace() -> String {
    "checkpoint.anchor".to_string()
}

fn default_checkpoint_anchor_interval_blocks() -> u64 {
    100
}

fn default_rotation_secs() -> u64 {
    3600
}

fn default_namespaces() -> Vec<NamespaceRuleset> {
    vec![
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "identity.citizen".into(),
                version: 1,
                rules_hash: "sha256:identity-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["registry.identity".into()]),
            validators: vec![citizen_types::NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "identity.kyc".into(),
                version: 1,
                rules_hash: "sha256:identity-kyc-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["SUBMIT_KYC","APPROVE_KYC","REVOKE_KYC"]}),
                },
                citizen_types::NamespaceRule {
                    name: "kyc_verification_policy".into(),
                    config: json!({"admin_namespace":"civic.admin"}),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "registry.land".into(),
                version: 1,
                rules_hash: "sha256:land-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["registry.land".into()]),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "prevent_double_transfer".into(),
                    config: json!({"object_id": "object_id"}),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "audit.procurement".into(),
                version: 1,
                rules_hash: "sha256:audit-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["audit.procurement".into()]),
            validators: vec![citizen_types::NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "governance.vote".into(),
                version: 1,
                rules_hash: "sha256:governance-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["governance.vote".into()]),
            validators: vec![citizen_types::NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "forms.commitment".into(),
                version: 1,
                rules_hash: "sha256:forms-commitment-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["forms.commitment".into()]),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "require_payload_fields".into(),
                    config: json!({
                        "fields": ["data_hash", "encrypted_form_url", "payload_wallet_signature.signer"],
                    }),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "builder.credits".into(),
                version: 1,
                rules_hash: "sha256:builder-credits-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["builder.credits".into()]),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "builder_credit_policy".into(),
                    config: json!({
                        "required_grant_approvals": 3,
                        "max_daily_spend": 5000,
                        "grant_approvers": [
                            {"id": "grant:ops-1", "public_key": "a28000878f6ad2d87478d4e217c042375d6254a52de30eda7ccb1e6063cdc9f8"},
                            {"id": "grant:ops-2", "public_key": "ce7b9bd48eb28da70be46149b4c390bfdbf063ee57d0c1c3d8671f043261275f"},
                            {"id": "grant:ops-3", "public_key": "33f916e23f89cafc8eb1cacaffbcc9fec622974b27383ed2491c7573427856bc"},
                            {"id": "grant:ops-4", "public_key": "8900579255c892112d9128bee22b01c2e96c6dd8942e80157ecddfd14982c1f2"},
                            {"id": "grant:ops-5", "public_key": "4c35b96dec331f6a59b4342559ad5d1bed7fdcb1eada43e10d0d79cfafc99811"}
                        ],
                        "programmable_multisig": {
                            "enabled": false,
                            "policy_id": "builder-credits-auto-v1",
                            "actors": ["automation.builder-credit-bot"],
                            "max_grant_amount": 1000
                        }
                    }),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "ops.multisig".into(),
                version: 1,
                rules_hash: "sha256:ops-multisig-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["ops.multisig".into()]),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "envelope_multisig_policy".into(),
                    config: json!({
                        "target_actions": ["APPROVAL_RECORD"],
                        "allowed_signers": [
                            "did:key:z6MkmGx93zW7M7jhjLSeXfhBF3nf6tDr7guP5AnbcW2CYwiV",
                            "did:key:z6MktN6wM6oqP4Q8zjKK6z7ecduf3aYvN5nM8m3Mp6R6Y2t8",
                            "did:key:z6Mks6xVwFNWQaYQJY9ycYzaPt6F6DRKCVhcdtrzXHNoS7ao"
                        ],
                        "threshold": 2,
                        "signature_scope": "canonical_payload_v1"
                    }),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "execution.module".into(),
                version: 1,
                rules_hash: "sha256:execution-module-default-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::from(["execution.module".into()]),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "wasm_runtime_policy".into(),
                    config: json!({
                        "allowed_module_classes": [
                            "deterministic-indexer",
                            "policy-guard",
                            "receipt-verifier",
                            "escrow",
                            "access-control",
                            "conditional-transfer"
                        ],
                        "required_governance_approvals": 3
                    }),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.proposal".into(),
                version: 1,
                rules_hash: "sha256:civic-proposal-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_PROPOSAL","CLOSE_PROPOSAL"]}),
                },
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.ballot".into(),
                version: 1,
                rules_hash: "sha256:civic-ballot-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "civic_voting_policy".into(),
                config: json!({
                    "proposal_namespace": "civic.proposal",
                    "valid_choices": ["yes", "no", "abstain"]
                }),
            }],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.admin".into(),
                version: 1,
                rules_hash: "sha256:civic-admin-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["ASSIGN_ADMIN","REVOKE_ADMIN"]}),
                },
                citizen_types::NamespaceRule {
                    name: "admin_assignment_policy".into(),
                    config: json!({}),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.election".into(),
                version: 1,
                rules_hash: "sha256:civic-election-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_ELECTION","CLOSE_ELECTION","ADD_RACE","REMOVE_RACE","ADD_CANDIDATE","REMOVE_CANDIDATE","UPDATE_RACE"]}),
                },
                citizen_types::NamespaceRule {
                    name: "civic_admin_gate".into(),
                    config: json!({"admin_namespace":"civic.admin"}),
                },
                citizen_types::NamespaceRule {
                    name: "election_race_policy".into(),
                    config: json!({}),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.election.ballot".into(),
                version: 1,
                rules_hash: "sha256:civic-election-ballot-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "election_ballot_policy".into(),
                    config: json!({
                        "election_namespace": "civic.election"
                    }),
                },
                citizen_types::NamespaceRule {
                    name: "ctzn_citizenship_policy".into(),
                    config: json!({
                        "ctzn_module_id": "ctzn-token.v1",
                        "required_schema": "citizenship"
                    }),
                },
                citizen_types::NamespaceRule {
                    name: "voter_jurisdiction_policy".into(),
                    config: json!({
                        "registry_namespace": "civic.registry",
                        "election_namespace": "civic.election"
                    }),
                },
            ],
        },
        NamespaceRuleset {
            descriptor: citizen_types::NamespaceDescriptor {
                namespace: "civic.registry".into(),
                version: 1,
                rules_hash: "sha256:civic-registry-v1".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                citizen_types::NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                citizen_types::NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["REGISTER_VOTER","UPDATE_JURISDICTION"]}),
                },
                citizen_types::NamespaceRule {
                    name: "voter_registration_policy".into(),
                    config: json!({
                        "admin_namespace": "civic.admin",
                        "kyc_namespace": "identity.kyc"
                    }),
                },
            ],
        },
    ]
}

fn default_network_id() -> String {
    "citizen-localnet".to_string()
}

fn default_manifest_enforce() -> bool {
    false
}

fn default_offline_sync_poll_secs() -> u64 {
    30
}

fn default_bind() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 9000))
}

enum NodeNetwork {
    Mock(MockNetwork),
    Quic(QuicNetwork),
}

#[async_trait::async_trait]
impl Network for NodeNetwork {
    async fn broadcast(&self, message: ConsensusMessage) -> Result<(), ProtocolError> {
        match self {
            NodeNetwork::Mock(inner) => inner.broadcast(message).await,
            NodeNetwork::Quic(inner) => inner.broadcast(message).await,
        }
    }

    async fn unicast(
        &self,
        target: &ValidatorId,
        message: ConsensusMessage,
    ) -> Result<(), ProtocolError> {
        match self {
            NodeNetwork::Mock(inner) => inner.unicast(target, message).await,
            NodeNetwork::Quic(inner) => inner.unicast(target, message).await,
        }
    }

    async fn subscribe(
        &self,
    ) -> Result<tokio::sync::mpsc::Receiver<ConsensusMessage>, ProtocolError> {
        match self {
            NodeNetwork::Mock(inner) => inner.subscribe().await,
            NodeNetwork::Quic(inner) => inner.subscribe().await,
        }
    }

    async fn update_validator_set(&self, snapshot: ValidatorSetSnapshot) {
        match self {
            NodeNetwork::Mock(inner) => inner.update_validator_set(snapshot).await,
            NodeNetwork::Quic(inner) => inner.update_validator_set(snapshot).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::AdmissionError;
    use citizen_storage::MemoryStorage;

    #[test]
    fn files_config_parses() {
        let contents = fs::read_to_string("../../config/solo/validator-solo-tn-files.toml")
            .expect("read config");
        match toml::from_str::<NodeConfig>(&contents) {
            Ok(config) => {
                assert_eq!(config.validator_id, "validator-solo-files");
                assert!(config.api_offchain_encrypted_files_v1_enabled);
                assert_eq!(config.api_port, 8185);
                assert!(config
                    .namespaces
                    .iter()
                    .any(|ns| ns.descriptor.namespace == "treasure.files"));
            }
            Err(err) => panic!("files config parse failed: {err}"),
        }
    }

    #[test]
    fn observers_are_parsed_separately_from_validators() {
        let config: NodeConfig = toml::from_str(
            r#"
validator_id = "validator-alpha"
[[validators]]
validator_id = "validator-alpha"
public_key = "aa"
[[observers]]
validator_id = "observer-eu"
public_key = "bb"
"#,
        )
        .expect("config should parse");

        assert_eq!(config.validators.len(), 1);
        assert_eq!(config.observers.len(), 1);
        assert_eq!(config.observers[0].validator_id, "observer-eu");
        assert_eq!(config.observers[0].public_key, "bb");
    }

    #[test]
    fn handshake_identity_is_role_agnostic() {
        let context = AdmissionContext {
            network_id: "citizen-localnet".to_string(),
            genesis_hash: "genesis-hash".to_string(),
            manifest_digest: "manifest-digest".to_string(),
            manifest_version: Some(3),
            validator_allowlist: BTreeMap::new(),
        };

        let validator_config = NodeConfig {
            node_role: NodeRole::Validator,
            startup_secret: Some("validator-shared-secret".to_string()),
            ..NodeConfig::default()
        };
        let observer_config = NodeConfig {
            node_role: NodeRole::Observer,
            startup_secret: Some("validator-shared-secret".to_string()),
            ..NodeConfig::default()
        };

        assert_eq!(
            validator_config.handshake_identity(&context),
            observer_config.handshake_identity(&context)
        );
    }

    #[test]
    fn startup_preflight_runtime_policy_is_role_agnostic() {
        let storage = MemoryStorage::new();

        let validator_config = NodeConfig {
            node_role: NodeRole::Validator,
            network_id: "citizen-othernet".to_string(),
            manifest_enforce: false,
            startup_secret: Some("role-agnostic-startup-secret".to_string()),
            ..NodeConfig::default()
        };
        let observer_config = NodeConfig {
            node_role: NodeRole::Observer,
            network_id: "citizen-othernet".to_string(),
            manifest_enforce: false,
            startup_secret: Some("role-agnostic-startup-secret".to_string()),
            ..NodeConfig::default()
        };

        let validator_result = run_preflight(&validator_config.admission_settings(), &storage);
        let observer_result = run_preflight(&observer_config.admission_settings(), &storage);

        if crate::admission::runtime_identity::RUNTIME_NETWORK_ID.is_some() {
            assert!(matches!(
                validator_result,
                Err(AdmissionError::RuntimeNetworkMismatch { .. })
            ));
            assert!(matches!(
                observer_result,
                Err(AdmissionError::RuntimeNetworkMismatch { .. })
            ));
        } else {
            assert!(validator_result.is_ok());
            assert!(observer_result.is_ok());
        }
    }

    #[test]
    fn admission_snapshot_uses_manifest_allowlist_when_present() {
        let config = NodeConfig {
            validator_id: "validator-alpha".to_string(),
            quorum_bps: 6_667,
            ..NodeConfig::default()
        };
        let mut allowlist = BTreeMap::new();
        allowlist.insert("validator-alpha".to_string(), "alpha-pubkey".to_string());
        allowlist.insert("validator-beta".to_string(), "beta-pubkey".to_string());
        let context = AdmissionContext {
            network_id: "citizen-localnet".to_string(),
            genesis_hash: "genesis-hash".to_string(),
            manifest_digest: "manifest-digest".to_string(),
            manifest_version: Some(3),
            validator_allowlist: allowlist,
        };

        let snapshot = config
            .build_admission_snapshot("alpha-pubkey", None, &context)
            .expect("manifest allowlist should be used");
        assert_eq!(snapshot.validators.len(), 2);
        assert_eq!(
            snapshot
                .validators
                .get("validator-beta")
                .expect("beta should exist")
                .public_key,
            "beta-pubkey"
        );
    }

    #[test]
    fn admission_snapshot_rejects_local_key_mismatch_against_manifest_allowlist() {
        let config = NodeConfig {
            validator_id: "validator-alpha".to_string(),
            ..NodeConfig::default()
        };
        let mut allowlist = BTreeMap::new();
        allowlist.insert("validator-alpha".to_string(), "alpha-pubkey".to_string());
        let context = AdmissionContext {
            network_id: "citizen-localnet".to_string(),
            genesis_hash: "genesis-hash".to_string(),
            manifest_digest: "manifest-digest".to_string(),
            manifest_version: Some(3),
            validator_allowlist: allowlist,
        };

        let result = config.build_admission_snapshot("different-pubkey", None, &context);
        assert!(result.is_err());
    }

    #[test]
    fn default_config_bootstraps_canonical_namespaces() {
        let config = NodeConfig::default();

        assert!(config
            .namespaces
            .iter()
            .any(|ruleset| ruleset.descriptor.namespace == "builder.credits"));
        assert!(config
            .namespaces
            .iter()
            .any(|ruleset| ruleset.descriptor.namespace == "forms.commitment"));
        assert!(config
            .namespaces
            .iter()
            .any(|ruleset| ruleset.descriptor.namespace == "execution.module"));
    }

    #[test]
    fn deserialization_uses_default_namespaces_when_omitted() {
        let config: NodeConfig = toml::from_str(
            r#"validator_id = "validator.local"
api_port = 9001"#,
        )
        .expect("config should deserialize");

        assert!(!config.namespaces.is_empty());
    }

    #[test]
    fn hybrid_signing_scheme_loads_into_validator_metadata() {
        let key = citizen_pqsign::HybridSigningKey::from_seeds(&"11".repeat(32), &"22".repeat(32))
            .expect("hybrid key");
        let config: NodeConfig = toml::from_str(&format!(
            r#"validator_id = "validator-alpha"
signing_scheme = "hybrid-ed25519-mldsa65"
signing_key_hex = "{}"
mldsa_signing_key_hex = "{}"
"#,
            key.ed25519_seed_hex(),
            key.mldsa_seed_hex()
        ))
        .expect("hybrid config deserializes");
        let hybrid_public_key = config
            .load_hybrid_signing_key()
            .expect("hybrid key loads")
            .expect("hybrid key present")
            .verifying_key()
            .public_key_hex();
        assert_eq!(hybrid_public_key, key.verifying_key().public_key_hex());
        let snapshot = config.build_validator_set(
            &key.verifying_key().ed25519_public_key_hex(),
            Some(hybrid_public_key.as_str()),
        );
        assert_eq!(
            snapshot
                .validators
                .get("validator-alpha")
                .expect("self validator")
                .hybrid_public_key
                .as_deref(),
            Some(hybrid_public_key.as_str())
        );
    }




    fn config_toml_paths(dir: &Path) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return paths;
        };
        for entry in entry_flatten(entries) {
            let path = entry.path();
            if path.is_dir() {
                paths.extend(config_toml_paths(&path));
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
                paths.push(path);
            }
        }
        paths
    }

    fn entry_flatten(entries: fs::ReadDir) -> Vec<fs::DirEntry> {
        entries.flatten().collect()
    }

    fn pq_enforcement_offenders(dir: &Path, status: &serde_json::Value) -> Vec<String> {
        let ready = status["status"].as_str() == Some("ready");
        let enforced: BTreeSet<String> = status["enforced_namespaces"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let mut offenders = Vec::new();
        for path in config_toml_paths(dir) {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(config) = toml::from_str::<NodeConfig>(&raw) else {
                continue;
            };
            for namespace in &config.namespaces {
                for rule in &namespace.validators {
                    if rule.name != "require_signature_scheme" {
                        continue;
                    }
                    let Some(scheme) = rule.config.get("scheme").and_then(|value| value.as_str())
                    else {
                        continue;
                    };
                    if scheme == "ed25519" {
                        continue;
                    }
                    if !ready && !enforced.contains(&namespace.descriptor.namespace) {
                        offenders.push(format!(
                            "{} requires {scheme} on {}",
                            path.display(),
                            namespace.descriptor.namespace
                        ));
                    }
                }
            }
        }
        offenders
    }

    #[test]
    fn pq_enforcement_requires_readiness_signoff() {
        let status_path = Path::new("../../config/pq/enforcement-status.json");
        let status: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(status_path).expect("enforcement status file is readable"),
        )
        .expect("enforcement status file is valid JSON");
        let gates = status["gates"].as_object().expect("gates object");
        for gate in [
            "audit",
            "fuzz_soak",
            "mobile_device_validation",
            "rollback_rehearsal",
        ] {
            assert!(gates.contains_key(gate), "status file must track the {gate} gate");
        }
        let offenders = pq_enforcement_offenders(Path::new("../../config"), &status);
        assert!(
            offenders.is_empty(),
            "post-quantum enforcement is gated on config/pq/enforcement-status.json: {offenders:?}"
        );
    }

    #[test]
    fn pq_enforcement_gate_blocks_until_ready() {
        let dir = std::env::temp_dir().join(format!(
            "citizen-pq-gate-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&dir).expect("temp config dir");
        fs::write(
            dir.join("validator.toml"),
            r#"validator_id = "validator-alpha"
[[namespaces]]
descriptor.namespace = "audit.procurement"
descriptor.version = 2
descriptor.rules_hash = "rules-v2"
descriptor.governed_by = "governance"
writers = []
[[namespaces.validators]]
name = "require_signature_scheme"
config = { scheme = "hybrid-ed25519-mldsa65" }
"#,
        )
        .expect("temp config");

        let pending: serde_json::Value = json!({
            "status": "pending",
            "gates": {
                "audit": {"state": "pending"},
                "fuzz_soak": {"state": "pending"},
                "mobile_device_validation": {"state": "pending"},
                "rollback_rehearsal": {"state": "pending"}
            },
            "enforced_namespaces": []
        });
        let offenders = pq_enforcement_offenders(&dir, &pending);
        assert_eq!(offenders.len(), 1, "pending status must block enforcement");

        let ready = json!({
            "status": "ready",
            "gates": {
                "audit": {"state": "closed"},
                "fuzz_soak": {"state": "green"},
                "mobile_device_validation": {"state": "passed"},
                "rollback_rehearsal": {"state": "rehearsed"}
            },
            "enforced_namespaces": ["audit.procurement"]
        });
        assert!(
            pq_enforcement_offenders(&dir, &ready).is_empty(),
            "ready status must allow the recorded namespace"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn triolet_configs_bootstrap_the_checkpoint_anchor_namespace() {
        for name in ["alpha", "beta", "gamma"] {
            let path = format!("../../config/triolet/validator-{name}-tn.toml");
            let raw =
                fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path}: {err}"));
            let config: NodeConfig =
                toml::from_str(&raw).unwrap_or_else(|err| panic!("parse {path}: {err}"));

            let anchor_namespace = config
                .namespaces
                .iter()
                .find(|ns| ns.descriptor.namespace == "checkpoint.anchor")
                .unwrap_or_else(|| panic!("{name} must bootstrap checkpoint.anchor"));
            assert!(
                anchor_namespace
                    .validators
                    .iter()
                    .any(|rule| rule.name == "checkpoint_anchor_policy"),
                "{name} must apply checkpoint_anchor_policy"
            );

            match (&config.checkpoint_anchor, name) {
                (Some(settings), "alpha") => {
                    assert_eq!(settings.namespace, "checkpoint.anchor");
                    assert_eq!(settings.interval_blocks, 20);
                    let key = citizen_pqsign::SlhDsaSigningKey::from_seed_hex(
                        &settings.signing_key_hex,
                    )
                    .expect("dev anchor seed parses");
                    let allowed = anchor_namespace.validators[0]
                        .config
                        .get("allowed_anchor_keys")
                        .and_then(serde_json::Value::as_array)
                        .expect("allowed_anchor_keys");
                    assert_eq!(
                        allowed[0].as_str(),
                        Some(key.verifying_key().public_key_hex().as_str()),
                        "alpha anchor key must match the allowlisted key"
                    );
                }
                (None, "beta") | (None, "gamma") => {}
                _ => panic!("{name} has an unexpected checkpoint_anchor configuration"),
            }
        }
    }


    #[test]
    fn rejects_mixed_validator_signing_schemes() {
        let mut config = NodeConfig::default();
        config.validators = vec![ConfigValidator {
            validator_id: "validator-beta".to_string(),
            public_key: "ab".repeat(32),
            hybrid_public_key: None,
            anchors: vec!["anchor-beta".to_string()],
        }];
        config
            .validate_signing_scheme_consistency()
            .expect("uniform ed25519 set is accepted");

        config.validators[0].hybrid_public_key = Some("cd".repeat(1984));
        let err = config
            .validate_signing_scheme_consistency()
            .expect_err("ed25519 node in a hybrid set must fail");
        assert!(err.to_string().contains("must match"));

        config.signing_scheme = Some("hybrid-ed25519-mldsa65".to_string());
        config
            .validate_signing_scheme_consistency()
            .expect("uniform hybrid set is accepted");

        config.validators[0].hybrid_public_key = None;
        let err = config
            .validate_signing_scheme_consistency()
            .expect_err("hybrid node in a classical set must fail");
        assert!(err.to_string().contains("must match"));
    }

    #[test]
    fn checkpoint_anchor_config_parses_and_rejects_bad_seeds() {
        let config: NodeConfig = toml::from_str(
            r#"validator_id = "validator-alpha"
[checkpoint_anchor]
signing_key_hex = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"
"#,
        )
        .expect("anchor config deserializes");
        let anchor = config.checkpoint_anchor.as_ref().expect("anchor config");
        assert_eq!(anchor.namespace, "checkpoint.anchor");
        assert_eq!(anchor.interval_blocks, 100);

        let mut invalid = config.clone();
        invalid.checkpoint_anchor.as_mut().expect("anchor config").signing_key_hex =
            "not-hex".to_string();
        match invalid.checkpoint_anchor_settings() {
            Ok(_) => panic!("invalid seed must fail at startup"),
            Err(err) => assert!(err.to_string().contains("invalid checkpoint anchor key")),
        }
    }

    fn anchor_block(height: u64) -> Block {
        Block {
            header: BlockHeader {
                height,
                prev_hash: if height == 0 {
                    "GENESIS".to_string()
                } else {
                    format!("height-{}", height - 1)
                },
                entry_root: "EMPTY".into(),
                proposer: "validator-alpha".into(),
                timestamp: 1_736_500_000 + height as i64,
                commit_proof: CommitProof {
                    aggregated_signature: String::new(),
                    participant_ids: Default::default(),
                    proof_scheme: None,
                },
            },
            entries: Vec::new(),
        }
    }

    #[test]
    fn checkpoint_anchor_emits_once_per_interval() {
        use citizen_storage::MemoryStorage;
        use citizen_types::{NamespaceDescriptor, NamespaceRule, NamespaceRuleset};
        use std::collections::BTreeSet;

        let storage = Arc::new(MemoryStorage::new());
        for height in 0..=3u64 {
            storage.store_block(anchor_block(height)).unwrap();
        }
        let ledger = Ledger::new(storage.clone(), KeyRegistry::new());
        let anchor_key = citizen_pqsign::SlhDsaSigningKey::from_seed_hex(&hex::encode(
            [21u8; citizen_pqsign::SLH_DSA_KEYGEN_SEED_BYTES],
        ))
        .expect("anchor key");
        ledger.bootstrap_namespaces(vec![NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "checkpoint.anchor".into(),
                version: 1,
                rules_hash: "anchor-v1".into(),
                governed_by: "governance".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "checkpoint_anchor_policy".into(),
                config: json!({"allowed_anchor_keys": [anchor_key.verifying_key().public_key_hex()]}),
            }],
        }]);
        let settings = CheckpointAnchorSettings {
            namespace: "checkpoint.anchor".into(),
            interval_blocks: 2,
            signing_key_hex: anchor_key.seed_hex(),
            validator_id: "validator-alpha".into(),
            validator_keypair: ValidatorKeypair::generate("validator-alpha".into()),
        };

        assert!(emit_checkpoint_anchor(&ledger, &settings).expect("first anchor"));
        let entries = ledger
            .storage()
            .namespace_entries(&"checkpoint.anchor".to_string())
            .expect("anchor entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].payload["height"], 3);
        assert!(entries[0].payload["anchor_signature"]
            .as_str()
            .expect("anchor signature")
            .starts_with("slhdsa-128s:"));

        assert!(
            !emit_checkpoint_anchor(&ledger, &settings).expect("second call"),
            "the interval has not elapsed yet"
        );

        for height in 4..=5u64 {
            storage.store_block(anchor_block(height)).unwrap();
        }
        assert!(emit_checkpoint_anchor(&ledger, &settings).expect("third anchor"));
        assert_eq!(
            ledger
                .storage()
                .namespace_entries(&"checkpoint.anchor".to_string())
                .expect("anchor entries")
                .len(),
            2
        );
    }

    #[test]
    fn parse_cli_args_defaults_to_node_toml() {
        let directive = parse_cli_args(vec!["citizen-node".to_string()]);

        assert_eq!(
            directive,
            CliDirective::Run {
                config_path: PathBuf::from("node.toml")
            }
        );
    }

    #[test]
    fn parse_cli_args_handles_help_flags() {
        assert_eq!(
            parse_cli_args(vec!["citizen-node".to_string(), "--help".to_string()]),
            CliDirective::PrintHelp
        );
        assert_eq!(
            parse_cli_args(vec!["citizen-node".to_string(), "-h".to_string()]),
            CliDirective::PrintHelp
        );
    }

    #[test]
    fn parse_cli_args_treats_non_flag_as_config_path() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "config/testnet/validator.toml".to_string(),
        ]);

        assert_eq!(
            directive,
            CliDirective::Run {
                config_path: PathBuf::from("config/testnet/validator.toml")
            }
        );
    }

    #[test]
    fn parse_cli_args_supports_export_blocks() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "export-blocks".to_string(),
            "config/node.toml".to_string(),
            "--from".to_string(),
            "1".to_string(),
            "--to".to_string(),
            "42".to_string(),
            "--out".to_string(),
            "/tmp/bundle.json".to_string(),
        ]);

        assert_eq!(
            directive,
            CliDirective::ExportBlocks {
                config_path: PathBuf::from("config/node.toml"),
                from_height: 1,
                to_height: 42,
                output: PathBuf::from("/tmp/bundle.json"),
            }
        );
    }

    #[test]
    fn parse_cli_args_supports_import_blocks() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "import-blocks".to_string(),
            "--config".to_string(),
            "config/node.toml".to_string(),
            "--in".to_string(),
            "/tmp/bundle.json".to_string(),
        ]);

        assert_eq!(
            directive,
            CliDirective::ImportBlocks {
                config_path: PathBuf::from("config/node.toml"),
                input: PathBuf::from("/tmp/bundle.json"),
            }
        );
    }

    #[test]
    fn parse_cli_args_supports_export_genesis() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "export-genesis".to_string(),
            "config/node.toml".to_string(),
            "--out".to_string(),
            "/tmp/genesis.json".to_string(),
        ]);

        assert_eq!(
            directive,
            CliDirective::ExportGenesis {
                config_path: PathBuf::from("config/node.toml"),
                output: PathBuf::from("/tmp/genesis.json"),
            }
        );
    }

    #[test]
    fn parse_cli_args_requires_export_genesis_output() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "export-genesis".to_string(),
        ]);

        assert!(matches!(directive, CliDirective::Invalid(_)));
    }

    #[test]
    fn parse_cli_args_rejects_incomplete_import_blocks() {
        let directive = parse_cli_args(vec![
            "citizen-node".to_string(),
            "import-blocks".to_string(),
        ]);

        assert!(matches!(directive, CliDirective::Invalid(_)));
    }

    #[test]
    fn offline_sync_config_fields_parse() {
        let config: NodeConfig = toml::from_str(
            r#"
validator_id = "validator-alpha"
offline_sync_enabled = true
offline_sync_bundle = "/var/lib/citizen/offline/bundle.json"
offline_sync_poll_interval_secs = 5
"#,
        )
        .expect("config should parse");

        assert!(config.offline_sync_enabled);
        assert_eq!(
            config.offline_sync_bundle,
            Some(PathBuf::from("/var/lib/citizen/offline/bundle.json"))
        );
        assert_eq!(config.offline_sync_poll_interval_secs, 5);
    }

    #[test]
    fn offline_sync_is_disabled_by_default() {
        let config = NodeConfig::default();
        assert!(!config.offline_sync_enabled);
        assert!(config.offline_sync_bundle.is_none());
        assert_eq!(
            config.offline_sync_poll_interval_secs,
            default_offline_sync_poll_secs()
        );
    }
}
