use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use citizen_consensus::ConsensusEngine;
use citizen_crypto::{
    sign_message, verifying_key_to_string, KeyRegistry, SignatureScheme, ValidatorKeypair,
};
use citizen_ledger::Ledger;
use citizen_network::{MessageCounters, MockNetwork, NetworkLatency};
use citizen_pqsign::{
    commit_proof_signing_message, sign_hybrid, HybridSigningKey, COMMIT_PROOF_SIGNING_DOMAIN,
    HYBRID_SIGNATURE_SCHEME_LABEL,
};
use citizen_storage::{LedgerStorage, MemoryStorage};
use citizen_types::{
    Block, BlockHeader, CommitProof, ConsensusConfig, EpochState, NetworkModel, ProtocolError,
    SimulationConfig, SimulationScenario, ValidatorMetadata, ValidatorPerformance,
    ValidatorSetSnapshot, ValidatorStatus,
};
use rand::seq::SliceRandom;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{info, warn};

pub type Result<T> = std::result::Result<T, ProtocolError>;

pub struct SimulationHarness {
    config: SimulationConfig,
    consensus_config: ConsensusConfig,
    network: Arc<MockNetwork>,
    nodes: Vec<SimNode>,
}

struct SimNode {
    id: String,
    consensus: Arc<ConsensusEngine<MockNetwork, MemoryStorage>>,
    ledger: Arc<Ledger<MemoryStorage>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SimulationReport {
    pub final_heights: BTreeMap<String, u64>,
    pub duration_secs: u64,
    pub message_counters: MessageCounters,
    pub latency_ms: LatencySummary,
    pub commit_proof_weight: CommitProofWeight,
    pub golden_artifact: Option<std::path::PathBuf>,
}

/// Commit-proof size for the validator set under test. The D1 parameter-set
/// gate reads these numbers: a hybrid commit proof carries one ML-DSA-65
/// signature per voting validator.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CommitProofWeight {
    pub signing_scheme: String,
    pub segment_bytes: usize,
    pub bytes_for_validator_set: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LatencySummary {
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub samples: usize,
}

impl SimulationHarness {
    pub fn new(config: SimulationConfig) -> Result<Self> {
        let consensus_config = ConsensusConfig {
            block_time_millis: 1_000,
            max_entries_per_block: 512,
            max_pending_gossiped_entries: 10_000,
            quorum_bps: 6_667,
            epoch_length_blocks: 100,
            heartbeat_interval_millis: 500,
            liveness_missed_prevote_threshold: 3,
        };
        let network = Arc::new(MockNetwork::new(latency_from_model(&config.network)));
        let (validators, snapshot) =
            build_validator_set(config.validators, &config.signing_scheme)?;
        let genesis = simulation_genesis_block();
        let mut nodes = Vec::new();
        for (id, keypair, hybrid_signer) in validators {
            let storage = Arc::new(MemoryStorage::new());
            storage.store_block(genesis.clone())?;
            let ledger = Arc::new(Ledger::new(storage.clone(), KeyRegistry::new()));
            let mut consensus = ConsensusEngine::new(
                id.clone(),
                keypair,
                consensus_config.clone(),
                network.clone(),
                ledger.clone(),
                snapshot.clone(),
            )?;
            if let Some(signer) = hybrid_signer {
                consensus = consensus.with_hybrid_signer(signer);
            }
            nodes.push(SimNode {
                id,
                consensus: Arc::new(consensus),
                ledger,
            });
        }
        Ok(Self {
            config,
            consensus_config,
            network,
            nodes,
        })
    }

    pub async fn execute(self, duration: Duration) -> Result<SimulationReport> {
        let mut handles: Vec<(String, JoinHandle<()>)> = Vec::new();
        for node in &self.nodes {
            let engine = node.consensus.clone();
            let id = node.id.clone();
            let handle = tokio::spawn(async move {
                if let Err(err) = engine.run().await {
                    tracing::error!(validator = %id, ?err, "consensus failure");
                }
            });
            handles.push((node.id.clone(), handle));
        }

        match self.config.scenario {
            SimulationScenario::Normal => {
                info!("scenario" = "normal", "duration_secs" = duration.as_secs());
                sleep(duration).await;
            }
            SimulationScenario::PartialFailure => {
                let failure_count =
                    std::cmp::max(1, (self.nodes.len() as f32 * 0.15).ceil() as usize);
                info!(
                    "scenario" = "partial_failure",
                    failure_count,
                    "note" = "stopping random validators mid-run"
                );
                sleep(duration / 2).await;
                let mut rng = rand::rng();
                let mut victims: Vec<_> = handles.iter_mut().collect();
                victims.shuffle(&mut rng);
                for (id, handle) in victims.into_iter().take(failure_count) {
                    warn!("validator" = %id, "action" = "abort" , "reason" = "simulated outage");
                    handle.abort();
                }
                sleep(duration / 2).await;
            }
            SimulationScenario::ActiveFailure10 => {
                simulate_active_failures(&mut handles, 0.10, duration).await;
            }
            SimulationScenario::ActiveFailure15 => {
                simulate_active_failures(&mut handles, 0.15, duration).await;
            }
            SimulationScenario::ActiveFailure30 => {
                simulate_active_failures(&mut handles, 0.30, duration).await;
            }
            SimulationScenario::QuorumLoss => {
                info!(
                    "scenario" = "quorum_loss",
                    "action" = "dropping subset until quorum broken"
                );
                sleep(duration / 3).await;
                let quorum_threshold =
                    quorum_count(self.nodes.len(), self.consensus_config.quorum_bps);
                let mut active = handles.len();
                for (id, handle) in &mut handles {
                    if active <= quorum_threshold {
                        break;
                    }
                    warn!("validator" = %id, "action" = "abort", "reason" = "forced quorum loss");
                    handle.abort();
                    active -= 1;
                }
                sleep(duration * 2 / 3).await;
            }
            SimulationScenario::MaliciousLeader => {
                info!(
                    "scenario" = "malicious_leader",
                    "note" = "introducing invalid proposals"
                );
                if let Some((_, handle)) = handles.first_mut() {
                    handle.abort();
                }
                sleep(duration).await;
            }
            SimulationScenario::ByzantineSubset => {
                info!(
                    "scenario" = "byzantine_subset",
                    "note" = "dropping 19% validators"
                );
                let byzantine = std::cmp::max(1, (self.nodes.len() as f32 * 0.19).floor() as usize);
                for (id, handle) in handles.iter_mut().take(byzantine) {
                    warn!("validator" = %id, "action" = "abort", "reason" = "byzantine simulation");
                    handle.abort();
                }
                sleep(duration).await;
            }
            SimulationScenario::NetworkPartition => {
                info!(
                    "scenario" = "network_partition",
                    "note" = "splitting validators 60/40"
                );
                sleep(duration / 2).await;
                // For simplicity, we just abort 40% of validators to mimic stalled partition.
                let drop_count = (self.nodes.len() as f32 * 0.4).round() as usize;
                for (id, handle) in handles.iter_mut().take(drop_count) {
                    warn!("validator" = %id, "action" = "abort", "reason" = "partition simulation");
                    handle.abort();
                }
                sleep(duration / 2).await;
            }
        }

        for (_, handle) in handles {
            handle.abort();
            let _ = handle.await;
        }

        let mut heights = BTreeMap::new();
        for node in &self.nodes {
            let height = node.ledger.storage().latest_height()?;
            heights.insert(node.id.clone(), height);
        }

        let (counters, latencies) = self.network.metrics().snapshot();
        let latency_ms = percentile_summary(latencies);
        let validator_ids: Vec<String> = self.nodes.iter().map(|node| node.id.clone()).collect();
        let commit_proof_weight =
            commit_proof_weight(&self.config.signing_scheme, &validator_ids)?;

        let report = SimulationReport {
            final_heights: heights,
            duration_secs: duration.as_secs(),
            message_counters: counters,
            latency_ms,
            commit_proof_weight,
            golden_artifact: None,
        };

        Ok(persist_golden(report)?)
    }
}

fn latency_from_model(model: &NetworkModel) -> NetworkLatency {
    NetworkLatency {
        min_ms: model.same_region_rtt_ms.0,
        max_ms: model.cross_region_rtt_ms.1,
        jitter_ms: model.jitter_ms,
        packet_loss: model.packet_loss,
    }
}

fn simulation_genesis_block() -> Block {
    Block {
        header: BlockHeader {
            height: 0,
            prev_hash: "GENESIS".to_string(),
            entry_root: "EMPTY".to_string(),
            proposer: "simulation-genesis".to_string(),
            timestamp: 0,
            commit_proof: CommitProof {
                aggregated_signature: String::new(),
                participant_ids: BTreeSet::new(),
                proof_scheme: None,
            },
        },
        entries: Vec::new(),
    }
}

#[derive(Clone)]
enum SimulationSigningScheme {
    Ed25519,
    Hybrid,
}

impl SimulationSigningScheme {
    fn parse(scheme: &str) -> Result<Self> {
        match SignatureScheme::parse_label(scheme)? {
            SignatureScheme::Ed25519 => Ok(Self::Ed25519),
            SignatureScheme::HybridEd25519MlDsa65 => Ok(Self::Hybrid),
            SignatureScheme::SlhDsa128s => Err(ProtocolError::crypto(
                "simulation does not support slhdsa-128s signing yet",
            )),
        }
    }
}

fn commit_proof_weight(scheme: &str, validator_ids: &[String]) -> Result<CommitProofWeight> {
    SimulationSigningScheme::parse(scheme)?;
    let signature_hex_len = if scheme == HYBRID_SIGNATURE_SCHEME_LABEL {
        let key = HybridSigningKey::generate();
        let message = commit_proof_signing_message(0, "simulation-block-hash");
        sign_hybrid(&key, COMMIT_PROOF_SIGNING_DOMAIN, message.as_bytes()).len()
    } else {
        let keypair = ValidatorKeypair::generate("simulation-measurement".to_string());
        let signature = sign_message(&keypair, b"simulation-block-hash");
        hex::encode(signature.to_bytes()).len()
    };
    let segment_bytes = validator_ids
        .iter()
        .map(|id| id.len() + 1 + signature_hex_len)
        .max()
        .unwrap_or(0);
    let bytes_for_validator_set = validator_ids
        .iter()
        .map(|id| id.len() + 1 + signature_hex_len)
        .sum::<usize>()
        + validator_ids.len().saturating_sub(1);
    Ok(CommitProofWeight {
        signing_scheme: scheme.to_string(),
        segment_bytes,
        bytes_for_validator_set,
    })
}

fn build_validator_set(
    count: usize,
    signing_scheme: &str,
) -> Result<(
    Vec<(String, ValidatorKeypair, Option<HybridSigningKey>)>,
    ValidatorSetSnapshot,
)> {
    let scheme = SimulationSigningScheme::parse(signing_scheme)?;
    let mut validators = Vec::new();
    let mut metadata = BTreeMap::new();
    for idx in 0..count {
        let id = format!("validator-{idx:03}");
        let (keypair, hybrid_signer, hybrid_public_key) = match scheme {
            SimulationSigningScheme::Ed25519 => {
                (ValidatorKeypair::generate(id.clone()), None, None)
            }
            SimulationSigningScheme::Hybrid => {
                let hybrid_signer = HybridSigningKey::generate();
                let ed25519_seed = hex::decode(hybrid_signer.ed25519_seed_hex())
                    .map_err(|err| ProtocolError::crypto(format!("invalid seed hex: {err}")))?;
                let keypair = ValidatorKeypair::from_secret_bytes(id.clone(), &ed25519_seed)?;
                let hybrid_public_key = hybrid_signer.verifying_key().public_key_hex();
                (keypair, Some(hybrid_signer), Some(hybrid_public_key))
            }
        };
        metadata.insert(
            id.clone(),
            ValidatorMetadata {
                validator_id: id.clone(),
                public_key: verifying_key_to_string(keypair.verifying_key()),
                anchors: vec![format!("simulation-node-{idx}")],
                joined_at: Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key,
            },
        );
        validators.push((id, keypair, hybrid_signer));
    }
    let snapshot = ValidatorSetSnapshot {
        height: 0,
        validators: metadata,
        quorum_bps: 6_667,
        epoch_state: EpochState {
            epoch: 0,
            epoch_length_blocks: 100,
            pending_replacements: Vec::new(),
            manifest_digest: "simulation-manifest".into(),
            last_seed: "genesis".into(),
        },
    };
    Ok((validators, snapshot))
}

fn quorum_count(total: usize, quorum_bps: u32) -> usize {
    ((total * quorum_bps as usize) + 9_999) / 10_000
}

async fn simulate_active_failures(
    handles: &mut [(String, JoinHandle<()>)],
    ratio: f32,
    duration: Duration,
) {
    let failure_count = std::cmp::max(1, (handles.len() as f32 * ratio).ceil() as usize);
    info!(
        "scenario" = "active_failure",
        failure_count,
        ratio,
        "note" = "dropping validators mid-epoch"
    );
    sleep(duration / 2).await;
    let mut rng = rand::rng();
    let mut victims: Vec<_> = handles.iter_mut().collect();
    victims.shuffle(&mut rng);
    for (id, handle) in victims.into_iter().take(failure_count) {
        warn!("validator" = %id, "action" = "abort", "reason" = "simulated active failure");
        handle.abort();
    }
    sleep(duration / 2).await;
}

fn percentile_summary(samples: Vec<u64>) -> LatencySummary {
    if samples.is_empty() {
        return LatencySummary {
            p50: 0,
            p90: 0,
            p99: 0,
            samples: 0,
        };
    }
    let mut sorted = samples;
    sorted.sort_unstable();
    let len = sorted.len();
    let percentile = |pct: f64| -> u64 {
        let idx = ((pct * len as f64).ceil() as usize).saturate_to(len.saturating_sub(1));
        sorted.get(idx).copied().unwrap_or(0)
    };
    LatencySummary {
        p50: percentile(0.50),
        p90: percentile(0.90),
        p99: percentile(0.99),
        samples: len,
    }
}

trait SaturatingIndex {
    fn saturate_to(self, max: usize) -> usize;
}

impl SaturatingIndex for usize {
    fn saturate_to(self, max: usize) -> usize {
        if self > max {
            max
        } else {
            self
        }
    }
}

fn persist_golden(mut report: SimulationReport) -> Result<SimulationReport> {
    let dir = std::path::PathBuf::from("reports/golden");
    std::fs::create_dir_all(&dir).map_err(ProtocolError::storage)?;
    let filename = format!(
        "report-{}.json",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let path = dir.join(filename);
    let json = serde_json::to_vec_pretty(&report).map_err(ProtocolError::storage)?;
    std::fs::write(&path, json).map_err(ProtocolError::storage)?;
    report.golden_artifact = Some(path);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn validator_ids(count: usize) -> Vec<String> {
        (0..count).map(|idx| format!("validator-{idx:03}")).collect()
    }

    fn median_micros(mut samples: Vec<u64>) -> u64 {
        samples.sort_unstable();
        samples[samples.len() / 2]
    }

    #[test]
    fn ed25519_commit_proof_weight_matches_hex_signature() {
        let weight = commit_proof_weight(SignatureScheme::Ed25519.as_label(), &validator_ids(50))
            .expect("ed25519 weight");
        assert_eq!(weight.signing_scheme, "ed25519");
        assert_eq!(weight.segment_bytes, "validator-000".len() + 1 + 128);
        assert_eq!(weight.bytes_for_validator_set, weight.segment_bytes * 50 + 49);
    }

    #[test]
    fn hybrid_commit_proof_weight_carries_mldsa_per_validator() {
        let weight = commit_proof_weight(HYBRID_SIGNATURE_SCHEME_LABEL, &validator_ids(50))
            .expect("hybrid weight");
        let signature_len =
            HYBRID_SIGNATURE_SCHEME_LABEL.len() + 1 + citizen_pqsign::HYBRID_SIGNATURE_BYTES * 2;
        assert_eq!(
            weight.signing_scheme,
            HYBRID_SIGNATURE_SCHEME_LABEL,
            "weight must report the scheme it measured"
        );
        assert_eq!(weight.segment_bytes, "validator-000".len() + 1 + signature_len);
        assert_eq!(weight.bytes_for_validator_set, weight.segment_bytes * 50 + 49);
        assert!(
            weight.bytes_for_validator_set < 350 * 1024,
            "50 hybrid validators stay under 350 KiB, got {}",
            weight.bytes_for_validator_set
        );
        let hundred = commit_proof_weight(HYBRID_SIGNATURE_SCHEME_LABEL, &validator_ids(100))
            .expect("hybrid weight");
        assert!(
            hundred.bytes_for_validator_set < 700 * 1024,
            "100 hybrid validators stay under 700 KiB, got {}",
            hundred.bytes_for_validator_set
        );
    }

    #[test]
    fn commit_proof_weight_rejects_unsupported_schemes() {
        assert!(commit_proof_weight("slhdsa-128s", &validator_ids(3)).is_err());
        assert!(commit_proof_weight("nonsense", &validator_ids(3)).is_err());
    }

    #[test]
    fn hybrid_validator_set_publishes_hybrid_keys() {
        let (validators, snapshot) =
            build_validator_set(3, HYBRID_SIGNATURE_SCHEME_LABEL).expect("hybrid set");
        assert_eq!(validators.len(), 3);
        assert!(validators.iter().all(|(_, _, signer)| signer.is_some()));
        assert!(snapshot
            .validators
            .values()
            .all(|metadata| metadata.hybrid_public_key.is_some()));
    }

    #[test]
    fn ed25519_validator_set_has_no_hybrid_keys() {
        let (validators, snapshot) =
            build_validator_set(3, SignatureScheme::Ed25519.as_label()).expect("ed25519 set");
        assert!(validators.iter().all(|(_, _, signer)| signer.is_none()));
        assert!(snapshot
            .validators
            .values()
            .all(|metadata| metadata.hybrid_public_key.is_none()));
    }

    #[test]
    fn hybrid_signing_is_slower_and_reports_baseline() {
        let iterations = 25;
        let keypair = ValidatorKeypair::generate("bench-ed25519".to_string());
        let mut ed_samples = Vec::with_capacity(iterations);
        for _ in 0..iterations {
            let started = Instant::now();
            let _ = sign_message(&keypair, b"simulation-benchmark");
            ed_samples.push(started.elapsed().as_micros() as u64);
        }

        let hybrid = HybridSigningKey::generate();
        let message = commit_proof_signing_message(1, "simulation-benchmark");
        let mut hybrid_samples = Vec::with_capacity(iterations);
        for _ in 0..iterations {
            let started = Instant::now();
            let _ = sign_hybrid(
                &hybrid,
                COMMIT_PROOF_SIGNING_DOMAIN,
                message.as_bytes(),
            );
            hybrid_samples.push(started.elapsed().as_micros() as u64);
        }

        let ed_median = median_micros(ed_samples);
        let hybrid_median = median_micros(hybrid_samples);
        eprintln!(
            "signing p50: ed25519={ed_median}us hybrid-ed25519-mldsa65={hybrid_median}us"
        );
        assert!(
            hybrid_median > ed_median,
            "hybrid signing must actually pay the ML-DSA cost"
        );
    }
}
