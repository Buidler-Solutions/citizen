use std::collections::HashMap;
use std::sync::Arc;

use citizen_ledger::Ledger;
use citizen_network::{ConsensusMessage, Network};
use citizen_storage::LedgerStorage;
use citizen_types::{Block, ProtocolError, ValidatorId};
use parking_lot::RwLock;
use tokio::time::{interval, Duration};
use tracing::{info, warn};

use crate::Result;

/// Read-only chain follower used by observer nodes.
///
/// Observers do not vote, propose, or write entries, but they must still track
/// the committed chain: otherwise their API serves genesis forever. This type
/// follows `Commit` broadcasts and pulls missing history with the same
/// `SyncRequest`/`SyncResponse` protocol validators use.
pub struct BlockSyncer<N, S>
where
    N: Network + 'static,
    S: LedgerStorage + 'static,
{
    validator_id: ValidatorId,
    network: Arc<N>,
    ledger: Arc<Ledger<S>>,
    peers: Vec<ValidatorId>,
    poll_interval: Duration,
    peer_tips: RwLock<HashMap<ValidatorId, u64>>,
}

impl<N, S> BlockSyncer<N, S>
where
    N: Network + 'static,
    S: LedgerStorage + 'static,
{
    pub fn new(
        validator_id: ValidatorId,
        network: Arc<N>,
        ledger: Arc<Ledger<S>>,
        peers: Vec<ValidatorId>,
        poll_interval: Duration,
    ) -> Self {
        Self {
            validator_id,
            network,
            ledger,
            peers,
            poll_interval,
            peer_tips: RwLock::new(HashMap::new()),
        }
    }

    /// Follow the chain until the inbox closes.
    pub async fn run(self: Arc<Self>) -> Result<()> {
        let mut inbox = self.network.subscribe().await?;
        // Kick off catch-up immediately so a restarted observer does not have
        // to wait for a heartbeat to learn it is behind.
        let _ = self.sync_once().await;

        let mut ticker = interval(self.poll_interval);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    // Observers poll unconditionally: they may never see a
                    // heartbeat (backoff, fresh join, filtered WAN), and a
                    // single unicast per interval is cheap.
                    if let Err(err) = self.sync_once().await {
                        warn!(?err, "observer sync tick failed");
                    }
                }
                message = inbox.recv() => {
                    match message {
                        Some(message) => {
                            if let Err(err) = self.handle_message(message).await {
                                warn!(?err, "observer sync message failed");
                            }
                        }
                        None => {
                            warn!("observer network inbox closed, sync loop exiting");
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn handle_message(&self, message: ConsensusMessage) -> Result<()> {
        match message {
            ConsensusMessage::Heartbeat {
                validator,
                observed_height,
            } => {
                self.peer_tips
                    .write()
                    .insert(validator, observed_height);
                if observed_height > self.latest_height()? {
                    self.sync_once().await?;
                }
                Ok(())
            }
            ConsensusMessage::Commit { height, block } => self.apply_or_resync(height, block).await,
            ConsensusMessage::SyncResponse { requester: _, blocks } => self.apply_batch(blocks).await,
            _ => Ok(()),
        }
    }

    /// Ask every known peer for the next window of blocks after the local tip.
    pub async fn sync_once(&self) -> Result<()> {
        if self.peers.is_empty() {
            return Ok(());
        }
        let local_height = self.latest_height()?;
        let from = local_height + 1;
        let to = self
            .peer_tip()
            .max(local_height + crate::MAX_BLOCKS_PER_SYNC_RESPONSE);
        info!(
            local_height,
            from, to, peers = self.peers.len(),
            "observer sync: requesting block window"
        );
        // Fan out without awaiting: a peer that is offline (or whose link is
        // filtered) must not delay the request to the peers that are up. Each
        // dial has its own connect timeout and the responses arrive through
        // the inbox, so the tick returns immediately.
        for peer in &self.peers {
            let network = Arc::clone(&self.network);
            let requester = self.validator_id.clone();
            let peer = peer.clone();
            tokio::spawn(async move {
                if let Err(err) = network
                    .unicast(
                        &peer,
                        ConsensusMessage::SyncRequest {
                            requester,
                            from_height: from,
                            to_height: to,
                        },
                    )
                    .await
                {
                    warn!(peer = %peer, ?err, "observer sync: request failed");
                }
            });
        }
        Ok(())
    }

    fn latest_height(&self) -> Result<u64> {
        Ok(self.ledger.storage().latest_height()?)
    }

    fn peer_tip(&self) -> u64 {
        self.peer_tips
            .read()
            .values()
            .copied()
            .max()
            .unwrap_or(0)
    }

    async fn apply_or_resync(&self, height: u64, block: Block) -> Result<()> {
        match self.apply_block(block) {
            Ok(()) => Ok(()),
            Err(err) => {
                warn!(height, ?err, "observer rejected broadcast block, pulling history");
                self.sync_once().await
            }
        }
    }

    async fn apply_batch(&self, blocks: Vec<Block>) -> Result<()> {
        let batch_len = blocks.len();
        let mut applied = 0usize;
        for block in blocks {
            let expected = self.latest_height()? + 1;
            if block.header.height < expected {
                continue;
            }
            if block.header.height != expected {
                warn!(
                    block_height = block.header.height,
                    expected,
                    "observer sync: non-contiguous block, re-requesting"
                );
                break;
            }
            match self.apply_block(block) {
                Ok(()) => applied += 1,
                Err(err) => {
                    warn!(?err, "observer sync: rejecting block, stopping batch");
                    break;
                }
            }
        }
        if applied > 0 {
            info!(applied, "observer sync applied blocks");
        }
        // Only continue when a *non-empty* full batch was applied. An empty
        // response means the peer has nothing past our tip, and re-requesting
        // immediately would spin in a tight loop and flood the network.
        if batch_len > 0 && applied == batch_len {
            self.sync_once().await?;
        }
        Ok(())
    }

    fn apply_block(&self, block: Block) -> Result<()> {
        let height = block.header.height;
        let latest = self.latest_height()?;
        if height <= latest {
            return Ok(());
        }
        if height != latest + 1 {
            return Err(ProtocolError::ConsensusViolation(format!(
                "observer cannot apply height {height} on top of local height {latest}"
            )));
        }
        // `apply_block` verifies the commit proof, the prev_hash link and every
        // entry policy, so observers never accept unverified history.
        self.ledger.apply_block(block)?;
        info!(height, "observer applied block");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use citizen_crypto::{hash_block_header, sign_message, KeyRegistry, ValidatorKeypair};
    use citizen_network::{MockNetwork, NetworkLatency};
    use citizen_storage::MemoryStorage;
    use citizen_types::{BlockHeader, CommitProof, LedgerEntry, NamespaceDescriptor};

    fn signed_block(height: u64, prev_hash: &str, kp: &ValidatorKeypair) -> Block {
        let mut header = BlockHeader {
            height,
            prev_hash: prev_hash.to_string(),
            entry_root: "EMPTY".to_string(),
            proposer: "validator-alpha".to_string(),
            timestamp: 1_700_000_000 + height as i64,
            commit_proof: CommitProof {
                aggregated_signature: String::new(),
                participant_ids: std::collections::BTreeSet::new(),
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

    fn make_syncer() -> (
        BlockSyncer<MockNetwork, MemoryStorage>,
        Arc<MockNetwork>,
        ValidatorKeypair,
    ) {
        let kp = ValidatorKeypair::generate("validator-alpha".to_string());
        let storage = Arc::new(MemoryStorage::new());
        let registry = KeyRegistry::new();
        registry.insert("validator-alpha".to_string(), *kp.verifying_key());
        let ledger = Arc::new(Ledger::new(storage, registry));
        ledger.bootstrap_namespaces(vec![citizen_types::NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "test.ns".into(),
                version: 1,
                rules_hash: "sha256:test".into(),
                governed_by: "governance.vote".into(),
            },
            writers: vec![].into_iter().collect(),
            validators: vec![],
        }]);

        let genesis = Block {
            header: BlockHeader {
                height: 0,
                prev_hash: "genesis".to_string(),
                entry_root: "EMPTY".to_string(),
                proposer: "validator-alpha".to_string(),
                timestamp: 1_700_000_000,
                commit_proof: CommitProof {
                    aggregated_signature: String::new(),
                    participant_ids: std::collections::BTreeSet::new(),
                    proof_scheme: None,
                },
            },
            entries: vec![],
        };
        ledger.storage().store_block(genesis).expect("genesis stores");

        let network = Arc::new(MockNetwork::new(NetworkLatency {
            min_ms: 0,
            max_ms: 0,
            jitter_ms: 0,
            packet_loss: 0.0,
        }));
        let syncer = BlockSyncer::new(
            "observer-1".to_string(),
            network.clone(),
            ledger,
            vec!["validator-alpha".to_string()],
            Duration::from_millis(50),
        );
        (syncer, network, kp)
    }

    fn genesis_hash(syncer: &BlockSyncer<MockNetwork, MemoryStorage>) -> String {
        let genesis = syncer
            .ledger
            .storage()
            .get_block(0)
            .unwrap()
            .expect("genesis present");
        hash_block_header(&genesis.header)
    }

    #[tokio::test]
    async fn applies_commit_at_next_height() {
        let (syncer, _network, kp) = make_syncer();
        let prev = genesis_hash(&syncer);
        let block1 = signed_block(1, &prev, &kp);

        syncer
            .handle_message(ConsensusMessage::Commit { height: 1, block: block1 })
            .await
            .unwrap();

        assert_eq!(syncer.ledger.storage().latest_height().unwrap(), 1);
    }

    #[tokio::test]
    async fn rejects_commit_without_valid_proof() {
        let (syncer, _network, kp) = make_syncer();
        let prev = genesis_hash(&syncer);
        let mut block1 = signed_block(1, &prev, &kp);
        block1.header.commit_proof = CommitProof {
            aggregated_signature: "local-dev-finality".to_string(),
            participant_ids: std::collections::BTreeSet::new(),
            proof_scheme: None,
        };

        syncer
            .handle_message(ConsensusMessage::Commit { height: 1, block: block1 })
            .await
            .unwrap();

        assert_eq!(syncer.ledger.storage().latest_height().unwrap(), 0);
    }

    #[tokio::test]
    async fn applies_sync_response_batches() {
        let (syncer, _network, kp) = make_syncer();
        let block1 = signed_block(1, &genesis_hash(&syncer), &kp);
        let hash1 = hash_block_header(&block1.header);
        let block2 = signed_block(2, &hash1, &kp);

        syncer
            .handle_message(ConsensusMessage::SyncResponse {
                requester: "observer-1".to_string(),
                blocks: vec![block1, block2],
            })
            .await
            .unwrap();

        assert_eq!(syncer.ledger.storage().latest_height().unwrap(), 2);
    }

    #[tokio::test]
    async fn empty_sync_response_does_not_spin() {
        let (syncer, network, _kp) = make_syncer();
        // Registered peer so sync_once would enqueue a unicast each time.
        let mut rx = network.register("validator-alpha".to_string()).await.expect("register");

        syncer
            .handle_message(ConsensusMessage::SyncResponse {
                requester: "observer-1".to_string(),
                blocks: vec![],
            })
            .await
            .expect("empty response is a no-op");

        // A tight loop would have produced requests immediately.
        let maybe = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(
            maybe.is_err(),
            "empty sync response triggered an immediate re-request"
        );
    }

    #[tokio::test]
    async fn observer_ignores_pending_entries() {
        let (syncer, _network, _kp) = make_syncer();
        let entry: LedgerEntry = serde_json::from_value(serde_json::json!({
            "entry_id": "22222222-2222-2222-2222-222222222222",
            "namespace": "test.ns",
            "action": "CREATE",
            "object_id": "obj-1",
            "payload": {},
            "author": "did:test:one",
            "signature": "sig",
            "timestamp": 1_700_000_001
        }))
        .expect("valid entry fixture");

        syncer
            .handle_message(ConsensusMessage::NewEntry(entry))
            .await
            .unwrap();

        assert!(syncer
            .ledger
            .storage()
            .namespace_entries(&"test.ns".to_string())
            .unwrap()
            .is_empty());
    }
}
