use async_trait::async_trait;
use blake3::Hasher;
use citizen_pqsign::{
    sign_hybrid, verify_hybrid, HybridSigningKey, HybridVerifyingKey, HANDSHAKE_SIGNING_DOMAIN,
};
use citizen_types::{
    Block, BlockHeader, GovernanceProposal, GovernanceVote, LedgerEntry, ProtocolError,
    ValidatorId, ValidatorSetSnapshot,
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey, PUBLIC_KEY_LENGTH};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, RwLock};
use tokio::time::{sleep, Duration};
use tokio_rustls::{TlsAcceptor, TlsConnector};
#[cfg(feature = "libp2p")]
use tracing::info;
use tracing::warn;

#[cfg(feature = "libp2p")]
use futures::StreamExt;
#[cfg(feature = "libp2p")]
use libp2p::{
    gossipsub::{self, MessageId, TopicHash},
    identity,
    swarm::SwarmEvent,
    PeerId, Swarm,
};
use quinn::{ClientConfig, Endpoint, RecvStream, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::fs;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, ProtocolError>;

/// True when this build serves QUIC with the post-quantum TLS provider.
pub const PQ_TLS_ENABLED: bool = cfg!(feature = "pq-tls");

/// TLS crypto provider used for QUIC. The default build enables `pq-tls` and
/// uses aws-lc-rs, which offers X25519MLKEM768 and, with `prefer-post-quantum`,
/// negotiates it ahead of the classical groups. `--no-default-features` falls
/// back to *ring* for targets without a C toolchain.
pub fn default_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    #[cfg(feature = "pq-tls")]
    {
        Arc::new(rustls::crypto::aws_lc_rs::default_provider())
    }
    #[cfg(not(feature = "pq-tls"))]
    {
        Arc::new(rustls::crypto::ring::default_provider())
    }
}

/// Installs the provider before any rustls config is built. When both providers
/// are compiled in, rustls refuses to pick one on its own.
fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let provider = default_crypto_provider().as_ref().clone();
        let _ = provider.install_default();
    }
}

/// Used only when `quic_tls` is not configured. Every node generates its own
/// self-signed certificate at startup, so certificate pinning cannot work
/// without a shared CA. Peer identity is still authenticated cryptographically
/// by the admission handshake, which is the real gate.
#[derive(Debug)]
struct AcceptAnyServerCert(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuicTlsConfig {
    pub cert_chain_path: PathBuf,
    pub private_key_path: PathBuf,
    pub ca_cert_path: PathBuf,
}

/// Per-peer delivery health. Prevents paying a full connection timeout for peers
/// that are unreachable (WAN flap, host down, network partition).
#[derive(Clone, Debug, Default)]
struct PeerStatus {
    consecutive_failures: u32,
    backoff_until: Option<Instant>,
    last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeerHealthSnapshot {
    pub validator_id: ValidatorId,
    pub consecutive_failures: u32,
    pub in_backoff: bool,
    pub backoff_remaining_ms: u64,
    pub last_error: Option<String>,
}

/// Upper bound on how long a single peer may hold up one broadcast.
const BROADCAST_PEER_TIMEOUT: StdDuration = StdDuration::from_millis(1_500);

/// A peer we have not heard from for this long is treated as restarted or dead,
/// so any cached outbound QUIC connection to it is dropped and redialled. QUIC
/// otherwise keeps writing into a zombie connection until its idle timeout.
const PEER_SILENCE_TIMEOUT: StdDuration = StdDuration::from_secs(3);
const PEER_BACKOFF_BASE: StdDuration = StdDuration::from_secs(2);
const PEER_BACKOFF_MAX: StdDuration = StdDuration::from_secs(10);

fn peer_backoff(failures: u32) -> StdDuration {
    let shift = failures.saturating_sub(1).min(4);
    PEER_BACKOFF_BASE
        .saturating_mul(1u32 << shift)
        .min(PEER_BACKOFF_MAX)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerHandshake {
    pub validator_id: ValidatorId,
    pub public_key: String,
    pub key_epoch: u64,
    pub network_id: String,
    pub genesis_hash: String,
    pub manifest_digest: String,
    pub nonce: u64,
    pub timestamp_ms: u64,
    pub psk_proof: Option<String>,
    /// Hybrid public key the peer claims, present only for hybrid peers. The
    /// Ed25519 half of it must equal `public_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_public_key: Option<String>,
    /// Composite signature over the handshake payload, present only when
    /// `hybrid_public_key` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_handshake_signature: Option<String>,
    pub handshake_signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandshakeIdentity {
    pub network_id: String,
    pub genesis_hash: String,
    pub manifest_digest: String,
    pub startup_secret: Option<String>,
    pub max_clock_skew: StdDuration,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WireMessage {
    handshake: PeerHandshake,
    message: ConsensusMessage,
}

#[derive(Serialize)]
struct HandshakeSigningPayload<'a> {
    validator_id: &'a str,
    public_key: &'a str,
    key_epoch: u64,
    network_id: &'a str,
    genesis_hash: &'a str,
    manifest_digest: &'a str,
    nonce: u64,
    timestamp_ms: u64,
    psk_proof: &'a Option<String>,
}

/// Payload variant used once a peer advertises a hybrid key. Keeping it
/// separate leaves Ed25519-only handshake preimages byte-identical, so nodes
/// that do not know about hybrid identities keep verifying them.
#[derive(Serialize)]
struct HandshakeSigningPayloadV2<'a> {
    validator_id: &'a str,
    public_key: &'a str,
    key_epoch: u64,
    network_id: &'a str,
    genesis_hash: &'a str,
    manifest_digest: &'a str,
    nonce: u64,
    timestamp_ms: u64,
    psk_proof: &'a Option<String>,
    hybrid_public_key: &'a str,
}

/// What a peer is allowed to do after a successful handshake. Observers hold a
/// read-only copy of the chain: they may pull blocks but never vote, propose or
/// write entries, and they carry no weight in quorum arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerRole {
    Validator,
    Observer,
}

#[derive(Clone)]
pub struct AdmissionControl {
    allowed: Arc<RwLock<HashMap<ValidatorId, String>>>,
    required_hybrid: Arc<RwLock<HashMap<ValidatorId, String>>>,
    observers: Arc<RwLock<HashMap<ValidatorId, String>>>,
    rotation_interval: StdDuration,
    current_epoch: Arc<RwLock<u64>>,
    last_rotation: Arc<RwLock<Instant>>,
    identity: HandshakeIdentity,
    replay_cache: Arc<RwLock<HashMap<String, u64>>>,
    metrics: Arc<AdmissionMetrics>,
}

#[derive(Default)]
struct AdmissionMetrics {
    handshake_reject_total: AtomicU64,
    psk_challenge_fail_total: AtomicU64,
    handshake_reject_total_by_reason: parking_lot::Mutex<HashMap<&'static str, u64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdmissionMetricsSnapshot {
    pub handshake_reject_total: u64,
    pub psk_challenge_fail_total: u64,
    pub handshake_reject_total_by_reason: HashMap<&'static str, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionRejectionReason {
    UnknownValidator,
    PublicKeyMismatch,
    HybridKeyMismatch,
    StaleKeyEpoch,
    NetworkIdentityMismatch,
    InvalidSystemTime,
    ClockSkewExceeded,
    ReplayDetected,
    MissingPskProof,
    InvalidPskProof,
    InvalidHandshakeSignature,
}

impl AdmissionControl {
    pub fn from_snapshot(
        snapshot: ValidatorSetSnapshot,
        rotation_interval: StdDuration,
        identity: HandshakeIdentity,
    ) -> Self {
        let allowed = snapshot
            .validators
            .iter()
            .map(|(id, meta)| (id.clone(), meta.public_key.clone()))
            .collect();
        let required_hybrid = snapshot
            .validators
            .iter()
            .filter_map(|(id, meta)| {
                meta.hybrid_public_key
                    .as_ref()
                    .map(|key| (id.clone(), key.clone()))
            })
            .collect();
        let control = Self::new_with_allowlist(allowed, rotation_interval, identity);
        if let Ok(mut guard) = control.required_hybrid.try_write() {
            *guard = required_hybrid;
        }
        control
    }

    pub fn new_with_allowlist(
        allowed: HashMap<ValidatorId, String>,
        rotation_interval: StdDuration,
        identity: HandshakeIdentity,
    ) -> Self {
        Self {
            allowed: Arc::new(RwLock::new(allowed)),
            required_hybrid: Arc::new(RwLock::new(HashMap::new())),
            observers: Arc::new(RwLock::new(HashMap::new())),
            rotation_interval,
            current_epoch: Arc::new(RwLock::new(0)),
            last_rotation: Arc::new(RwLock::new(Instant::now())),
            identity,
            replay_cache: Arc::new(RwLock::new(HashMap::new())),
            metrics: Arc::new(AdmissionMetrics::default()),
        }
    }

    pub async fn update_snapshot(&self, snapshot: ValidatorSetSnapshot) {
        let mut allowed = self.allowed.write().await;
        allowed.clear();
        allowed.extend(
            snapshot
                .validators
                .iter()
                .map(|(id, meta)| (id.clone(), meta.public_key.clone())),
        );
        drop(allowed);

        let mut required_hybrid = self.required_hybrid.write().await;
        required_hybrid.clear();
        required_hybrid.extend(snapshot.validators.iter().filter_map(|(id, meta)| {
            meta.hybrid_public_key
                .as_ref()
                .map(|key| (id.clone(), key.clone()))
        }));
    }

    pub async fn allows(&self, handshake: &PeerHandshake) -> bool {
        self.check_handshake(handshake).await.is_ok()
    }

    pub async fn check_handshake(
        &self,
        handshake: &PeerHandshake,
    ) -> std::result::Result<(), AdmissionRejectionReason> {
        self.check_handshake_role(handshake).await.map(|_| ())
    }

    /// Resolve the peer role from the receiver's own allowlists, then run the
    /// shared identity checks. The role is never taken from the sender, so a
    /// peer cannot claim validator rights.
    pub async fn check_handshake_role(
        &self,
        handshake: &PeerHandshake,
    ) -> std::result::Result<PeerRole, AdmissionRejectionReason> {
        let role = {
            let allowed = self.allowed.read().await;
            match allowed.get(&handshake.validator_id) {
                Some(expected_key) => {
                    if expected_key != &handshake.public_key {
                        return Err(self.reject(AdmissionRejectionReason::PublicKeyMismatch));
                    }
                    PeerRole::Validator
                }
                None => {
                    drop(allowed);
                    let observers = self.observers.read().await;
                    match observers.get(&handshake.validator_id) {
                        Some(expected_key) => {
                            if expected_key != &handshake.public_key {
                                return Err(
                                    self.reject(AdmissionRejectionReason::PublicKeyMismatch)
                                );
                            }
                            PeerRole::Observer
                        }
                        None => {
                            return Err(
                                self.reject(AdmissionRejectionReason::UnknownValidator)
                            )
                        }
                    }
                }
            }
        };

        self.check_identity_and_proof(handshake).await?;
        self.check_required_hybrid_key(handshake).await?;
        Ok(role)
    }

    /// Validators that publish a hybrid key must present it, matching, in their
    /// handshake. Otherwise an attacker could downgrade the peer identity back
    /// to Ed25519 only.
    async fn check_required_hybrid_key(
        &self,
        handshake: &PeerHandshake,
    ) -> std::result::Result<(), AdmissionRejectionReason> {
        let required_hybrid = self.required_hybrid.read().await;
        let Some(required) = required_hybrid.get(&handshake.validator_id) else {
            return Ok(());
        };
        match handshake.hybrid_public_key.as_deref() {
            Some(actual) if actual.eq_ignore_ascii_case(required) => Ok(()),
            _ => Err(self.reject(AdmissionRejectionReason::HybridKeyMismatch)),
        }
    }

    pub async fn is_validator(&self, validator_id: &str) -> bool {
        self.allowed.read().await.contains_key(validator_id)
    }

    pub async fn update_observers(&self, observers: HashMap<ValidatorId, String>) {
        let mut guard = self.observers.write().await;
        guard.clear();
        guard.extend(observers);
    }

    async fn check_identity_and_proof(
        &self,
        handshake: &PeerHandshake,
    ) -> std::result::Result<(), AdmissionRejectionReason> {
        let epoch = self.current_epoch.read().await;
        if handshake.key_epoch < *epoch {
            return Err(self.reject(AdmissionRejectionReason::StaleKeyEpoch));
        }
        drop(epoch);

        if handshake.network_id != self.identity.network_id
            || handshake.genesis_hash != self.identity.genesis_hash
            || handshake.manifest_digest != self.identity.manifest_digest
        {
            return Err(self.reject(AdmissionRejectionReason::NetworkIdentityMismatch));
        }

        let now_ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_millis() as u64,
            Err(_) => return Err(self.reject(AdmissionRejectionReason::InvalidSystemTime)),
        };
        let skew_ms = self.identity.max_clock_skew.as_millis() as u64;
        if handshake.timestamp_ms.saturating_add(skew_ms) < now_ms
            || now_ms.saturating_add(skew_ms) < handshake.timestamp_ms
        {
            return Err(self.reject(AdmissionRejectionReason::ClockSkewExceeded));
        }

        if !verify_handshake_signature(handshake) {
            return Err(self.reject(AdmissionRejectionReason::InvalidHandshakeSignature));
        }

        let replay_key = format!(
            "{}:{}:{}",
            handshake.validator_id, handshake.nonce, handshake.timestamp_ms
        );
        {
            let replay_cache = self.replay_cache.read().await;
            if replay_cache.contains_key(&replay_key) {
                return Err(self.reject(AdmissionRejectionReason::ReplayDetected));
            }
        }

        if let Some(secret) = &self.identity.startup_secret {
            let Some(psk_proof) = &handshake.psk_proof else {
                return Err(self.reject(AdmissionRejectionReason::MissingPskProof));
            };
            let expected = derive_psk_proof(secret, handshake);
            if !constant_time_eq(expected.as_bytes(), psk_proof.as_bytes()) {
                return Err(self.reject(AdmissionRejectionReason::InvalidPskProof));
            }
        }

        let mut replay_cache = self.replay_cache.write().await;
        replay_cache.insert(replay_key, now_ms);
        if replay_cache.len() > 4096 {
            replay_cache.retain(|_, observed_ms| now_ms.saturating_sub(*observed_ms) <= skew_ms);
        }
        Ok(())
    }

    pub async fn maybe_rotate(&self) -> u64 {
        let mut epoch = self.current_epoch.write().await;
        let mut last_rotation = self.last_rotation.write().await;
        if last_rotation.elapsed() >= self.rotation_interval {
            *epoch += 1;
            *last_rotation = Instant::now();
        }
        *epoch
    }

    pub async fn current_epoch(&self) -> u64 {
        *self.current_epoch.read().await
    }

    pub fn identity(&self) -> HandshakeIdentity {
        self.identity.clone()
    }

    pub fn metrics_snapshot(&self) -> AdmissionMetricsSnapshot {
        AdmissionMetricsSnapshot {
            handshake_reject_total: self.metrics.handshake_reject_total.load(Ordering::Relaxed),
            psk_challenge_fail_total: self
                .metrics
                .psk_challenge_fail_total
                .load(Ordering::Relaxed),
            handshake_reject_total_by_reason: self
                .metrics
                .handshake_reject_total_by_reason
                .lock()
                .clone(),
        }
    }

    fn reject(&self, reason: AdmissionRejectionReason) -> AdmissionRejectionReason {
        self.metrics
            .handshake_reject_total
            .fetch_add(1, Ordering::Relaxed);
        *self
            .metrics
            .handshake_reject_total_by_reason
            .lock()
            .entry(reason.as_metric_label())
            .or_insert(0) += 1;
        if matches!(
            reason,
            AdmissionRejectionReason::MissingPskProof | AdmissionRejectionReason::InvalidPskProof
        ) {
            self.metrics
                .psk_challenge_fail_total
                .fetch_add(1, Ordering::Relaxed);
        }
        reason
    }
}

impl AdmissionRejectionReason {
    fn as_metric_label(&self) -> &'static str {
        match self {
            AdmissionRejectionReason::UnknownValidator => "unknown_validator",
            AdmissionRejectionReason::PublicKeyMismatch => "public_key_mismatch",
            AdmissionRejectionReason::HybridKeyMismatch => "hybrid_key_mismatch",
            AdmissionRejectionReason::StaleKeyEpoch => "stale_key_epoch",
            AdmissionRejectionReason::NetworkIdentityMismatch => "network_identity_mismatch",
            AdmissionRejectionReason::InvalidSystemTime => "invalid_system_time",
            AdmissionRejectionReason::ClockSkewExceeded => "clock_skew_exceeded",
            AdmissionRejectionReason::ReplayDetected => "replay_detected",
            AdmissionRejectionReason::MissingPskProof => "missing_psk_proof",
            AdmissionRejectionReason::InvalidPskProof => "invalid_psk_proof",
            AdmissionRejectionReason::InvalidHandshakeSignature => "invalid_handshake_signature",
        }
    }
}

fn derive_psk_proof(secret: &str, handshake: &PeerHandshake) -> String {
    let mut hasher = Hasher::new();
    hasher.update(secret.as_bytes());
    hasher.update(handshake.validator_id.as_bytes());
    hasher.update(handshake.public_key.as_bytes());
    hasher.update(handshake.network_id.as_bytes());
    hasher.update(handshake.genesis_hash.as_bytes());
    hasher.update(handshake.manifest_digest.as_bytes());
    hasher.update(&handshake.key_epoch.to_le_bytes());
    hasher.update(&handshake.nonce.to_le_bytes());
    hasher.update(&handshake.timestamp_ms.to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

fn handshake_signing_payload(handshake: &PeerHandshake) -> Vec<u8> {
    match handshake.hybrid_public_key.as_deref() {
        Some(hybrid_public_key) => bincode::serialize(&HandshakeSigningPayloadV2 {
            validator_id: &handshake.validator_id,
            public_key: &handshake.public_key,
            key_epoch: handshake.key_epoch,
            network_id: &handshake.network_id,
            genesis_hash: &handshake.genesis_hash,
            manifest_digest: &handshake.manifest_digest,
            nonce: handshake.nonce,
            timestamp_ms: handshake.timestamp_ms,
            psk_proof: &handshake.psk_proof,
            hybrid_public_key,
        }),
        None => bincode::serialize(&HandshakeSigningPayload {
            validator_id: &handshake.validator_id,
            public_key: &handshake.public_key,
            key_epoch: handshake.key_epoch,
            network_id: &handshake.network_id,
            genesis_hash: &handshake.genesis_hash,
            manifest_digest: &handshake.manifest_digest,
            nonce: handshake.nonce,
            timestamp_ms: handshake.timestamp_ms,
            psk_proof: &handshake.psk_proof,
        }),
    }
    .unwrap_or_default()
}

fn sign_handshake(signing_key: &SigningKey, handshake: &PeerHandshake) -> String {
    let payload = handshake_signing_payload(handshake);
    let signature = signing_key.sign(&payload);
    hex::encode(signature.to_bytes())
}

fn sign_handshake_hybrid(key: &HybridSigningKey, handshake: &PeerHandshake) -> String {
    let payload = handshake_signing_payload(handshake);
    sign_hybrid(key, HANDSHAKE_SIGNING_DOMAIN, &payload)
}

fn verify_handshake_signature(handshake: &PeerHandshake) -> bool {
    let pk_bytes = match hex::decode(&handshake.public_key) {
        Ok(bytes) if bytes.len() == PUBLIC_KEY_LENGTH => bytes,
        _ => return false,
    };
    let mut pk_array = [0u8; PUBLIC_KEY_LENGTH];
    pk_array.copy_from_slice(&pk_bytes);
    let verifying_key = match VerifyingKey::from_bytes(&pk_array) {
        Ok(key) => key,
        Err(_) => return false,
    };
    let signature_bytes = match hex::decode(&handshake.handshake_signature) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    let signature = match Signature::from_slice(&signature_bytes) {
        Ok(signature) => signature,
        Err(_) => return false,
    };
    let payload = handshake_signing_payload(handshake);
    if verifying_key.verify(&payload, &signature).is_err() {
        return false;
    }

    match handshake.hybrid_public_key.as_deref() {
        None => handshake.hybrid_handshake_signature.is_none(),
        Some(hybrid_public_key) => {
            let Some(hybrid_signature) = handshake.hybrid_handshake_signature.as_deref() else {
                return false;
            };
            let Ok(hybrid_key) = HybridVerifyingKey::from_public_key_hex(hybrid_public_key) else {
                return false;
            };
            // The hybrid key must belong to the same identity as the Ed25519
            // key, otherwise a peer could attach somebody else's hybrid half.
            if !hybrid_key
                .ed25519_public_key_hex()
                .eq_ignore_ascii_case(&handshake.public_key)
            {
                return false;
            }
            verify_hybrid(
                &hybrid_key,
                HANDSHAKE_SIGNING_DOMAIN,
                &payload,
                hybrid_signature,
            )
            .is_ok()
        }
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (l, r) in left.iter().zip(right.iter()) {
        diff |= l ^ r;
    }
    diff == 0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ConsensusMessage {
    Propose(BlockProposal),
    Heartbeat {
        validator: ValidatorId,
        observed_height: u64,
    },
    PreVote {
        height: u64,
        validator: ValidatorId,
        hash: String,
        signature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit_signature: Option<String>,
    },
    Commit {
        height: u64,
        block: Block,
    },
    GovernanceProposal(GovernanceProposal),
    GovernanceVote(GovernanceVote),
    NewEntry(LedgerEntry),
    SyncRequest {
        requester: ValidatorId,
        from_height: u64,
        to_height: u64,
    },
    SyncResponse {
        requester: ValidatorId,
        blocks: Vec<Block>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct MessageCounters {
    pub broadcasts: u64,
    pub unicasts: u64,
    pub dropped: u64,
}

#[derive(Default)]
pub struct NetworkMetrics {
    counters: parking_lot::Mutex<MessageCounters>,
    latencies_ms: parking_lot::RwLock<Vec<u64>>,
}

impl NetworkMetrics {
    pub fn record_delay(&self, delay: Duration, dropped: bool, is_unicast: bool) {
        let mut counters = self.counters.lock();
        if dropped {
            counters.dropped += 1;
            return;
        }
        if is_unicast {
            counters.unicasts += 1;
        } else {
            counters.broadcasts += 1;
        }
        self.latencies_ms
            .write()
            .push(delay.as_millis().min(u128::from(u64::MAX)) as u64);
    }

    pub fn snapshot(&self) -> (MessageCounters, Vec<u64>) {
        (
            self.counters.lock().clone(),
            self.latencies_ms.read().clone(),
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockProposal {
    pub header: BlockHeader,
    pub entries: Vec<LedgerEntry>,
    pub round: u64,
}

#[async_trait]
pub trait Network: Send + Sync {
    async fn broadcast(&self, message: ConsensusMessage) -> Result<()>;
    async fn unicast(&self, target: &ValidatorId, message: ConsensusMessage) -> Result<()>;
    async fn subscribe(&self) -> Result<mpsc::Receiver<ConsensusMessage>>;
    async fn update_validator_set(&self, snapshot: ValidatorSetSnapshot);
}

#[derive(Clone)]
pub struct MockNetwork {
    latency: NetworkLatency,
    peers: Arc<RwLock<HashMap<ValidatorId, mpsc::Sender<ConsensusMessage>>>>,
    broadcaster: broadcast::Sender<ConsensusMessage>,
    metrics: Arc<NetworkMetrics>,
}

#[derive(Clone, Copy, Debug)]
pub struct NetworkLatency {
    pub min_ms: u64,
    pub max_ms: u64,
    pub jitter_ms: u64,
    pub packet_loss: f64,
}

impl NetworkLatency {
    fn sample_delay(&self) -> Duration {
        let mut rng = rand::rng();
        let base = rng.random_range(self.min_ms..=self.max_ms);
        let jitter = rng.random_range(0..=self.jitter_ms);
        Duration::from_millis(base + jitter)
    }

    fn drop_packet(&self) -> bool {
        let mut rng = rand::rng();
        rng.random_bool(self.packet_loss)
    }
}

impl MockNetwork {
    pub fn new(latency: NetworkLatency) -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            latency,
            peers: Arc::new(RwLock::new(HashMap::new())),
            broadcaster: tx,
            metrics: Arc::new(NetworkMetrics::default()),
        }
    }

    pub async fn register(
        &self,
        validator: ValidatorId,
    ) -> Result<mpsc::Receiver<ConsensusMessage>> {
        let (tx, rx) = mpsc::channel(256);
        self.peers.write().await.insert(validator, tx);
        Ok(rx)
    }

    async fn deliver(&self, message: ConsensusMessage) -> Result<()> {
        let dropped = self.latency.drop_packet();
        let delay = self.latency.sample_delay();
        sleep(delay).await;
        if !dropped {
            let _ = self.broadcaster.send(message);
        } else {
            warn!("network dropping packet");
        }
        self.metrics.record_delay(delay, dropped, false);
        Ok(())
    }

    pub fn metrics(&self) -> Arc<NetworkMetrics> {
        self.metrics.clone()
    }
}

#[async_trait]
impl Network for MockNetwork {
    async fn broadcast(&self, message: ConsensusMessage) -> Result<()> {
        self.deliver(message).await
    }

    async fn unicast(&self, target: &ValidatorId, message: ConsensusMessage) -> Result<()> {
        let dropped = self.latency.drop_packet();
        let delay = self.latency.sample_delay();
        sleep(delay).await;
        if !dropped {
            if let Some(peer) = self.peers.read().await.get(target) {
                peer.send(message).await.map_err(|err| {
                    ProtocolError::ConsensusViolation(format!(
                        "failed to unicast to {target}: {err}"
                    ))
                })?;
            }
        } else {
            warn!(target, "network dropping unicast packet");
        }
        self.metrics.record_delay(delay, dropped, true);
        Ok(())
    }

    async fn subscribe(&self) -> Result<mpsc::Receiver<ConsensusMessage>> {
        let mut rx = self.broadcaster.subscribe();
        let (tx, client_rx) = mpsc::channel(256);
        tokio::spawn(async move {
            while let Ok(message) = rx.recv().await {
                if tx.send(message).await.is_err() {
                    break;
                }
            }
        });
        Ok(client_rx)
    }

    async fn update_validator_set(&self, _snapshot: ValidatorSetSnapshot) {
        // MockNetwork has no admission control — no-op
    }
}

#[cfg(feature = "libp2p")]
#[derive(Clone)]
pub struct Libp2pNetwork {
    swarm: Arc<tokio::sync::Mutex<Swarm<gossipsub::Behaviour>>>,
    topic: gossipsub::IdentTopic,
    subscribers: Arc<RwLock<Vec<mpsc::Sender<ConsensusMessage>>>>,
    validators: Arc<RwLock<HashMap<ValidatorId, PeerId>>>,
}

#[cfg(feature = "libp2p")]
impl Libp2pNetwork {
    pub async fn new(listen_addr: SocketAddr, validator_id: ValidatorId) -> Result<Self> {
        let local_key = identity::Keypair::generate_ed25519();
        let local_peer_id = PeerId::from(local_key.public());
        info!(%validator_id, %local_peer_id, "libp2p peer initialized");

        let mut gossipsub_config = gossipsub::ConfigBuilder::default()
            .message_id_fn(|message: &gossipsub::Message| {
                MessageId::from(blake3::hash(&message.data).to_hex().to_string())
            })
            .validate_messages()
            .validation_mode(gossipsub::ValidationMode::Strict)
            .build()
            .map_err(ProtocolError::storage)?;
        gossipsub_config.max_transmit_size = 1024 * 1024;

        let auth_keys = gossipsub::MessageAuthenticity::Signed(local_key.clone());
        let mut behaviour = gossipsub::Behaviour::new(auth_keys, gossipsub_config)
            .map_err(ProtocolError::storage)?;
        let topic = gossipsub::IdentTopic::new("citizen/consensus");
        behaviour
            .subscribe(&topic)
            .map_err(ProtocolError::ConsensusViolation)?;

        let transport = libp2p::tokio_development_transport(local_key.clone())
            .await
            .map_err(ProtocolError::storage)?;
        let mut swarm = Swarm::with_tokio_executor(transport, behaviour, local_peer_id);
        let addr = format!("/ip4/{}/tcp/{}", listen_addr.ip(), listen_addr.port())
            .parse()
            .map_err(ProtocolError::storage)?;
        Swarm::listen_on(&mut swarm, addr).map_err(ProtocolError::storage)?;

        let network = Self {
            swarm: Arc::new(tokio::sync::Mutex::new(swarm)),
            topic,
            subscribers: Arc::new(RwLock::new(Vec::new())),
            validators: Arc::new(RwLock::new(HashMap::new())),
        };
        network.spawn_event_loop();
        Ok(network)
    }

    pub async fn add_peer(&self, validator: ValidatorId, peer: PeerId) {
        self.validators.write().await.insert(validator, peer);
    }

    fn spawn_event_loop(&self) {
        let swarm = self.swarm.clone();
        let topic = self.topic.clone();
        let subscribers = self.subscribers.clone();
        let validators = self.validators.clone();
        tokio::spawn(async move {
            let mut swarm = swarm.lock().await;
            loop {
                match swarm.next().await {
                    Some(SwarmEvent::Behaviour(gossipsub::Event::Message {
                        propagation_source: _,
                        message,
                        ..
                    })) => {
                        if message.topic != TopicHash::from_raw(topic.hash()) {
                            continue;
                        }
                        let allowed_peers = validators.read().await;
                        if let Some(source) = message.source {
                            if !allowed_peers.values().any(|peer| peer == &source) {
                                warn!(?source, "libp2p message rejected by admission policy");
                                continue;
                            }
                        }
                        if let Ok(consensus) =
                            serde_json::from_slice::<ConsensusMessage>(&message.data)
                        {
                            let senders = subscribers.read().await.clone();
                            for tx in senders {
                                let _ = tx.send(consensus.clone()).await;
                            }
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        });
    }
}

#[cfg(feature = "libp2p")]
#[async_trait]
impl Network for Libp2pNetwork {
    async fn broadcast(&self, message: ConsensusMessage) -> Result<()> {
        let mut swarm = self.swarm.lock().await;
        let data = serde_json::to_vec(&message).map_err(ProtocolError::storage)?;
        swarm
            .behaviour_mut()
            .publish(self.topic.clone(), data)
            .map_err(|err| ProtocolError::ConsensusViolation(err.to_string()))?;
        Ok(())
    }

    async fn unicast(&self, _target: &ValidatorId, message: ConsensusMessage) -> Result<()> {
        // libp2p gossipsub does not guarantee direct unicast; we tag payload with target
        // and rely on consumer-side filtering.
        self.broadcast(message).await
    }

    async fn subscribe(&self) -> Result<mpsc::Receiver<ConsensusMessage>> {
        let (tx, rx) = mpsc::channel(256);
        self.subscribers.write().await.push(tx);
        Ok(rx)
    }
}

/// How peers are dialled: QUIC over UDP, TLS over TCP, or QUIC with a TCP
/// fallback for networks that filter UDP. Inbound connections are always
/// accepted on both transports, so a peer that can only reach one of them
/// still syncs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    #[default]
    Auto,
    Quic,
    Tcp,
}

/// An outbound TLS-over-TCP link to a peer. QUIC carries one message per
/// bidirectional stream; TCP keeps one link open and frames messages with a
/// 4-byte big-endian length prefix.
struct TcpSession {
    write: tokio::sync::Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>,
}

#[derive(Clone)]
enum PeerLink {
    Quic(quinn::Connection),
    Tcp(Arc<TcpSession>),
}

async fn write_frame<W>(writer: &mut W, data: &[u8]) -> std::io::Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    let len = u32::try_from(data.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(data).await?;
    writer.flush().await
}

async fn read_frame<R>(reader: &mut R) -> std::io::Result<Vec<u8>>
where
    R: AsyncReadExt + Unpin,
{
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid frame length {len}"),
        ));
    }
    let mut data = vec![0u8; len];
    reader.read_exact(&mut data).await?;
    Ok(data)
}

#[derive(Clone)]
pub struct QuicNetwork {
    endpoint: Endpoint,
    peers: Arc<RwLock<HashMap<ValidatorId, SocketAddr>>>,
    subscribers: broadcast::Sender<ConsensusMessage>,
    client_cfg: ClientConfig,
    tls_connector: TlsConnector,
    transport: TransportMode,
    admission: Arc<AdmissionControl>,
    local_validator_id: ValidatorId,
    local_public_key: String,
    local_signing_key: Option<Arc<SigningKey>>,
    local_hybrid_signing_key: Option<Arc<HybridSigningKey>>,
    connections: Arc<tokio::sync::Mutex<HashMap<ValidatorId, PeerLink>>>,
    peer_health: Arc<RwLock<HashMap<ValidatorId, PeerStatus>>>,
    peer_last_inbound: Arc<RwLock<HashMap<ValidatorId, Instant>>>,
}

impl QuicNetwork {
    pub async fn new(
        bind_addr: SocketAddr,
        peer_map: HashMap<ValidatorId, SocketAddr>,
        admission: Arc<AdmissionControl>,
        local_validator_id: ValidatorId,
        local_public_key: String,
        local_signing_key: Option<Arc<SigningKey>>,
        local_hybrid_signing_key: Option<Arc<HybridSigningKey>>,
        tls_config: Option<QuicTlsConfig>,
        transport_mode: TransportMode,
    ) -> Result<Self> {
        install_crypto_provider();
        let tls_config_configured = tls_config.is_some();
        let (certificate_chain, private_key, root_certs) = if let Some(config) = tls_config {
            let certificate_chain = vec![load_certificate(&config.cert_chain_path)?];
            let private_key = load_private_key(&config.private_key_path)?;
            let root_certs = vec![load_certificate(&config.ca_cert_path)?];
            (certificate_chain, private_key, root_certs)
        } else {
            let cert = generate_simple_self_signed(["citizen.local".into()])
                .map_err(ProtocolError::storage)?;
            let priv_key_bytes = cert.signing_key.serialize_der();
            let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(priv_key_bytes));
            let cert_der = CertificateDer::from(cert.cert);
            (vec![cert_der.clone()], private_key, vec![cert_der])
        };

        let mut transport = quinn::TransportConfig::default();
        transport.max_idle_timeout(Some(quinn::IdleTimeout::from(
            quinn::VarInt::from_u32(10_000),
        )));
        transport.keep_alive_interval(Some(StdDuration::from_secs(3)));
        transport.initial_mtu(1200);
        transport.stream_receive_window(quinn::VarInt::from_u32(2 * 1024 * 1024));
        transport.receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024));
        #[cfg(target_os = "macos")]
        {
            transport.mtu_discovery_config(None);
        }
        let transport = Arc::new(transport);

        // Build the rustls configs with an explicit provider. quinn's
        // convenience constructors (with_single_cert, with_root_certificates)
        // pick their provider through an internal cfg that prefers *ring*
        // whenever the ring feature is compiled in, which is the case for
        // every build here. Building with `default_crypto_provider()` means a
        // pq-tls build really negotiates X25519MLKEM768 (and can present an
        // ML-DSA certificate chain) instead of silently falling back to the
        // classical provider.
        let provider = default_crypto_provider();
        let rustls_server = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(ProtocolError::storage)?
                .with_no_client_auth()
                .with_single_cert(certificate_chain, private_key)
                .map_err(ProtocolError::storage)?,
        );
        let quic_server = quinn::crypto::rustls::QuicServerConfig::try_from(Arc::clone(&rustls_server))
            .map_err(ProtocolError::storage)?;
        let mut server_config = ServerConfig::with_crypto(Arc::new(quic_server));
        server_config.transport_config(Arc::clone(&transport));
        let endpoint =
            Endpoint::server(server_config, bind_addr).map_err(ProtocolError::storage)?;
        let rustls_client = Arc::new(if tls_config_configured {
            let mut roots = RootCertStore::empty();
            let _ = roots.add_parsable_certificates(root_certs);
            rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(ProtocolError::storage)?
                .with_root_certificates(roots)
                .with_no_client_auth()
        } else {
            rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(ProtocolError::storage)?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert(provider)))
                .with_no_client_auth()
        });
        let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(Arc::clone(&rustls_client))
            .map_err(ProtocolError::storage)?;
        let mut client_cfg = ClientConfig::new(Arc::new(quic_crypto));
        client_cfg.transport_config(Arc::clone(&transport));

        // TLS over TCP shares the same certificate chain and provider, so
        // peers that cannot use UDP still get the same post-quantum
        // handshake (X25519MLKEM768 is UDP-specific only in QUIC; over TCP
        // rustls still negotiates the hybrid group and the ML-DSA chain).
        let tcp_listener = tokio::net::TcpListener::bind(bind_addr)
            .await
            .map_err(ProtocolError::storage)?;
        let tls_acceptor = TlsAcceptor::from(Arc::clone(&rustls_server));
        let tls_connector = TlsConnector::from(Arc::clone(&rustls_client));

        let (tx, _) = broadcast::channel(1024);
        let network = Self {
            endpoint,
            peers: Arc::new(RwLock::new(peer_map)),
            subscribers: tx,
            client_cfg,
            tls_connector,
            transport: transport_mode,
            admission,
            local_validator_id,
            local_public_key,
            local_signing_key,
            local_hybrid_signing_key,
            connections: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            peer_health: Arc::new(RwLock::new(HashMap::new())),
            peer_last_inbound: Arc::new(RwLock::new(HashMap::new())),
        };
        network.spawn_accept_loop();
        network.spawn_tcp_accept_loop(tcp_listener, tls_acceptor);
        network.spawn_silent_peer_reaper();
        tracing::info!(
            bind = %bind_addr,
            transport = ?transport_mode,
            "peer transports ready (QUIC/UDP and TLS/TCP on the same port)"
        );
        Ok(network)
    }

    pub async fn update_validator_snapshot(&self, snapshot: ValidatorSetSnapshot) {
        self.admission.update_snapshot(snapshot).await;
    }

    /// Register read-only observers. They are intentionally kept out of the
    /// validator set, so they never affect quorum.
    pub async fn update_observer_allowlist(&self, observers: HashMap<ValidatorId, String>) {
        self.admission.update_observers(observers).await;
    }

    pub async fn update_peers(&self, peer_map: HashMap<ValidatorId, SocketAddr>) {
        let mut peers = self.peers.write().await;
        peers.clear();
        peers.extend(peer_map);
    }

    pub async fn add_peer(&self, validator_id: ValidatorId, addr: SocketAddr) {
        self.peers.write().await.insert(validator_id, addr);
    }

    pub async fn peer_health_snapshot(&self) -> Vec<PeerHealthSnapshot> {
        let now = Instant::now();
        let health = self.peer_health.read().await;
        let mut snapshot: Vec<PeerHealthSnapshot> = health
            .iter()
            .map(|(validator_id, status)| {
                let remaining = status
                    .backoff_until
                    .map(|until| until.saturating_duration_since(now))
                    .unwrap_or_default();
                PeerHealthSnapshot {
                    validator_id: validator_id.clone(),
                    consecutive_failures: status.consecutive_failures,
                    in_backoff: !remaining.is_zero(),
                    backoff_remaining_ms: remaining.as_millis() as u64,
                    last_error: status.last_error.clone(),
                }
            })
            .collect();
        snapshot.sort_by(|left, right| left.validator_id.cmp(&right.validator_id));
        snapshot
    }

    async fn record_peer_success(&self, validator: &ValidatorId) {
        let mut health = self.peer_health.write().await;
        match health.get_mut(validator) {
            Some(status) if status.consecutive_failures > 0 => {
                status.consecutive_failures = 0;
                status.backoff_until = None;
                status.last_error = None;
                drop(health);
                tracing::info!(validator = %validator, "peer reachable again, backoff cleared");
            }
            Some(_) => {}
            None => {}
        }
    }

    async fn record_peer_failure(&self, validator: &ValidatorId, error: String) {
        let (failures, backoff) = {
            let mut health = self.peer_health.write().await;
            let status = health.entry(validator.clone()).or_default();
            status.consecutive_failures = status.consecutive_failures.saturating_add(1);
            let backoff = peer_backoff(status.consecutive_failures);
            status.backoff_until = Some(Instant::now() + backoff);
            status.last_error = Some(error.clone());
            (status.consecutive_failures, backoff)
        };
        if failures == 1 || failures % 10 == 0 {
            warn!(
                validator = %validator,
                failures,
                backoff_ms = backoff.as_millis() as u64,
                error = %error,
                "peer unreachable, backing off"
            );
        }
    }

    pub async fn discover_bootstrap(&self, bootstrap_addrs: &[SocketAddr]) {
        for addr in bootstrap_addrs {
            tracing::info!(%addr, "dialing bootstrap node");
            match self.endpoint.connect(*addr, "citizen.local") {
                Ok(_conn) => {
                    tracing::info!(%addr, "bootstrap connection established");
                }
                Err(err) => {
                    tracing::warn!(%addr, %err, "bootstrap dial failed");
                }
            }
        }
    }

    /// Validators exchange heartbeats continuously, so a validator that goes
    /// quiet for `PEER_SILENCE_TIMEOUT` has almost certainly restarted or died.
    /// Closing the cached connection makes the next send dial a fresh one
    /// instead of writing into a zombie QUIC connection.
    fn spawn_silent_peer_reaper(&self) {
        let connections = Arc::clone(&self.connections);
        let last_inbound = Arc::clone(&self.peer_last_inbound);
        let admission = self.admission.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PEER_SILENCE_TIMEOUT / 3);
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let silent: Vec<ValidatorId> = {
                    let seen = last_inbound.read().await;
                    seen.iter()
                        .filter(|(_, at)| now.duration_since(**at) > PEER_SILENCE_TIMEOUT)
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                if silent.is_empty() {
                    continue;
                }
                let mut conns = connections.lock().await;
                for validator in silent {
                    if !admission.is_validator(&validator).await {
                        continue;
                    }
                    if let Some(link) = conns.remove(&validator) {
                        if let PeerLink::Quic(conn) = link {
                            conn.close(0u32.into(), b"peer-silent");
                        }
                        warn!(peer = %validator, "closing connection to silent validator");
                    }
                }
            }
        });
    }

    fn spawn_accept_loop(&self) {
        let endpoint = self.endpoint.clone();
        let tx = self.subscribers.clone();
        let admission = self.admission.clone();
        let health = Arc::clone(&self.peer_health);
        let connections = Arc::clone(&self.connections);
        let last_inbound = Arc::clone(&self.peer_last_inbound);
        tokio::spawn(async move {
            const CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
            while let Some(connecting) = endpoint.accept().await {
                let tx = tx.clone();
                let admission = admission.clone();
                let health = Arc::clone(&health);
                let connections = Arc::clone(&connections);
                let last_inbound = Arc::clone(&last_inbound);
                tokio::spawn(async move {
                    match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
                        Ok(Ok(conn)) => {
                            QuicNetwork::spawn_connection_reader(
                                conn,
                                tx.clone(),
                                admission.clone(),
                                Arc::clone(&health),
                                Arc::clone(&connections),
                                Arc::clone(&last_inbound),
                            );
                        }
                        Ok(Err(_)) => {}
                        Err(_) => {
                            tracing::warn!("QUIC accept handshake timed out after {:?}", CONNECT_TIMEOUT);
                        }
                    }
                });
            }
        });
    }

    /// Reads every bidirectional stream a peer opens on an established
    /// connection. Both sides run this, so a response (for example a
    /// SyncResponse to an observer) can travel back on the connection the
    /// request used, even when the responder cannot dial the requester.
    fn spawn_connection_reader(
        conn: quinn::Connection,
        tx: broadcast::Sender<ConsensusMessage>,
        admission: Arc<AdmissionControl>,
        health: Arc<RwLock<HashMap<ValidatorId, PeerStatus>>>,
        connections: Arc<tokio::sync::Mutex<HashMap<ValidatorId, PeerLink>>>,
        last_inbound: Arc<RwLock<HashMap<ValidatorId, Instant>>>,
    ) {
        tokio::spawn(async move {
            loop {
                match conn.accept_bi().await {
                    Ok((send, recv)) => {
                        QuicNetwork::spawn_reader(
                            tx.clone(),
                            admission.clone(),
                            conn.clone(),
                            recv,
                            Arc::clone(&health),
                            Arc::clone(&connections),
                            Arc::clone(&last_inbound),
                        );
                        drop(send);
                    }
                    Err(_) => break,
                }
            }
        });
    }

    fn spawn_reader(
        tx: broadcast::Sender<ConsensusMessage>,
        admission: Arc<AdmissionControl>,
        conn: quinn::Connection,
        mut recv: RecvStream,
        health: Arc<RwLock<HashMap<ValidatorId, PeerStatus>>>,
        connections: Arc<tokio::sync::Mutex<HashMap<ValidatorId, PeerLink>>>,
        last_inbound: Arc<RwLock<HashMap<ValidatorId, Instant>>>,
    ) {
        tokio::spawn(async move {
            loop {
                match recv.read_to_end(16 * 1024 * 1024).await {
                    Ok(data) if data.is_empty() => break,
                    Ok(data) => match serde_json::from_slice::<WireMessage>(&data) {
                        Ok(wire) => {
                            let admitted = QuicNetwork::handle_wire(
                                wire,
                                &tx,
                                &admission,
                                &health,
                                &connections,
                                &last_inbound,
                            )
                            .await;
                            let Some(validator_id) = admitted else {
                                break;
                            };
                            // Cache the peer-initiated link so replies (for
                            // example a SyncResponse to an observer, which
                            // usually cannot be dialled back) ride the
                            // connection the peer opened.
                            connections
                                .lock()
                                .await
                                .entry(validator_id)
                                .or_insert_with(|| PeerLink::Quic(conn.clone()));
                        }
                        Err(err) => {
                            tracing::warn!(bytes = data.len(), ?err, "quic deserialize failed");
                        }
                    },
                    Err(_) => break,
                }
            }
        });
    }

    /// Accepts TLS over TCP on the same address/port as QUIC. Every frame is
    /// one `WireMessage`, length-prefixed with four big-endian bytes.
    fn spawn_tcp_accept_loop(&self, listener: tokio::net::TcpListener, acceptor: TlsAcceptor) {
        let tx = self.subscribers.clone();
        let admission = self.admission.clone();
        let health = Arc::clone(&self.peer_health);
        let connections = Arc::clone(&self.connections);
        let last_inbound = Arc::clone(&self.peer_last_inbound);
        tokio::spawn(async move {
            const CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
            loop {
                let Ok((stream, addr)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                let admission = admission.clone();
                let health = Arc::clone(&health);
                let connections = Arc::clone(&connections);
                let last_inbound = Arc::clone(&last_inbound);
                tokio::spawn(async move {
                    let tls = match tokio::time::timeout(CONNECT_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(tls)) => tls,
                        Ok(Err(err)) => {
                            tracing::debug!(%addr, %err, "TCP TLS handshake failed");
                            return;
                        }
                        Err(_) => {
                            tracing::debug!(%addr, "TCP TLS handshake timed out");
                            return;
                        }
                    };
                    let (mut read_half, write_half) = tokio::io::split(tls);
                    let session = Arc::new(TcpSession {
                        write: tokio::sync::Mutex::new(Box::new(write_half)),
                    });
                    loop {
                        match read_frame(&mut read_half).await {
                            Ok(data) => match serde_json::from_slice::<WireMessage>(&data) {
                                Ok(wire) => {
                                    let admitted = QuicNetwork::handle_wire(
                                        wire,
                                        &tx,
                                        &admission,
                                        &health,
                                        &connections,
                                        &last_inbound,
                                    )
                                    .await;
                                    let Some(validator_id) = admitted else {
                                        break;
                                    };
                                    connections
                                        .lock()
                                        .await
                                        .entry(validator_id)
                                        .or_insert_with(|| PeerLink::Tcp(Arc::clone(&session)));
                                }
                                Err(err) => {
                                    tracing::warn!(%addr, bytes = data.len(), ?err, "tcp deserialize failed");
                                }
                            },
                            Err(_) => break,
                        }
                    }
                });
            }
        });
    }

    /// Shared message handling for both transports. Returns the authenticated
    /// validator id when the admission policy accepted the peer, and `None`
    /// when it rejected the peer, which closes the stream/link.
    async fn handle_wire(
        wire: WireMessage,
        tx: &broadcast::Sender<ConsensusMessage>,
        admission: &AdmissionControl,
        health: &RwLock<HashMap<ValidatorId, PeerStatus>>,
        connections: &tokio::sync::Mutex<HashMap<ValidatorId, PeerLink>>,
        last_inbound: &RwLock<HashMap<ValidatorId, Instant>>,
    ) -> Option<ValidatorId> {
        let msg_type = match &wire.message {
            ConsensusMessage::Propose(_) => "Propose",
            ConsensusMessage::Heartbeat { .. } => "Heartbeat",
            ConsensusMessage::PreVote { .. } => "PreVote",
            ConsensusMessage::Commit { .. } => "Commit",
            ConsensusMessage::GovernanceProposal(_) => "GovProposal",
            ConsensusMessage::GovernanceVote(_) => "GovVote",
            ConsensusMessage::NewEntry(e) => {
                tracing::info!(from = %wire.handshake.validator_id, entry_id = %e.entry_id, namespace = %e.namespace, "peer recv NewEntry");
                "NewEntry"
            }
            ConsensusMessage::SyncRequest { .. } => "SyncRequest",
            ConsensusMessage::SyncResponse { .. } => "SyncResponse",
        };
        tracing::trace!(%msg_type, from = %wire.handshake.validator_id, "peer recv");
        match admission.check_handshake_role(&wire.handshake).await {
            Ok(role) => {
                // An authenticated inbound message proves the peer is
                // reachable, so clear any outbound backoff.
                let was_unreachable = {
                    let mut health = health.write().await;
                    match health.get_mut(&wire.handshake.validator_id) {
                        Some(status) if status.consecutive_failures > 0 => {
                            status.consecutive_failures = 0;
                            status.backoff_until = None;
                            status.last_error = None;
                            true
                        }
                        _ => false,
                    }
                };
                let was_silent = {
                    let mut seen = last_inbound.write().await;
                    let previous =
                        seen.insert(wire.handshake.validator_id.clone(), Instant::now());
                    previous
                        .map(|at| at.elapsed() > PEER_SILENCE_TIMEOUT)
                        .unwrap_or(false)
                };
                if was_unreachable || was_silent {
                    // The peer came back from an outage, so any cached
                    // outbound connection is stale. Drop it so the next send
                    // dials fresh.
                    if let Some(link) = connections
                        .lock()
                        .await
                        .remove(&wire.handshake.validator_id)
                    {
                        if let PeerLink::Quic(conn) = link {
                            conn.close(0u32.into(), b"peer-restarted");
                        }
                    }
                }
                if role == PeerRole::Observer && !observer_may_send(&wire.message) {
                    warn!(
                        validator = %wire.handshake.validator_id,
                        msg = msg_type,
                        "dropping message a read-only observer may not send"
                    );
                    return Some(wire.handshake.validator_id);
                }
                let validator_id = wire.handshake.validator_id.clone();
                let _ = tx.send(wire.message);
                Some(validator_id)
            }
            Err(reason) => {
                warn!(
                    validator = %wire.handshake.validator_id,
                    ?reason,
                    "message rejected by admission policy; closing stream"
                );
                None
            }
        }
    }

    async fn send_frame(&self, target: &ValidatorId, data: &[u8]) -> Result<()> {
        const TIMEOUT: StdDuration = StdDuration::from_secs(5);
        let cached = {
            let conns = self.connections.lock().await;
            conns.get(target).cloned()
        };
        if let Some(link) = cached {
            match self.write_link(&link, data, TIMEOUT).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    tracing::debug!(%target, ?err, "cached peer link failed; redialling");
                    self.connections.lock().await.remove(target);
                }
            }
        }
        let link = self.dial(target).await?;
        if let PeerLink::Quic(conn) = &link {
            QuicNetwork::spawn_connection_reader(
                conn.clone(),
                self.subscribers.clone(),
                Arc::clone(&self.admission),
                Arc::clone(&self.peer_health),
                Arc::clone(&self.connections),
                Arc::clone(&self.peer_last_inbound),
            );
        }
        self.write_link(&link, data, TIMEOUT).await?;
        self.connections.lock().await.insert(target.clone(), link);
        Ok(())
    }

    async fn write_link(
        &self,
        link: &PeerLink,
        data: &[u8],
        timeout: StdDuration,
    ) -> Result<()> {
        match link {
            PeerLink::Quic(conn) => {
                let (mut send, _recv) = tokio::time::timeout(timeout, conn.open_bi())
                    .await
                    .map_err(|_| ProtocolError::timeout("QUIC stream open timed out"))?
                    .map_err(ProtocolError::storage)?;
                tokio::time::timeout(timeout, send.write_all(data))
                    .await
                    .map_err(|_| ProtocolError::timeout("QUIC write timed out"))?
                    .map_err(ProtocolError::storage)?;
                send.finish().map_err(ProtocolError::storage)?;
            }
            PeerLink::Tcp(session) => {
                let mut write = session.write.lock().await;
                tokio::time::timeout(timeout, write_frame(&mut *write, data))
                    .await
                    .map_err(|_| ProtocolError::timeout("TCP write timed out"))?
                    .map_err(ProtocolError::storage)?;
            }
        }
        Ok(())
    }

    async fn dial(&self, target: &ValidatorId) -> Result<PeerLink> {
        let addr = {
            let peers = self.peers.read().await;
            peers.get(target).copied().ok_or_else(|| {
                ProtocolError::ConsensusViolation(format!("unknown peer {target}"))
            })?
        };
        match self.transport {
            TransportMode::Quic => self.dial_quic(addr).await.map(PeerLink::Quic),
            TransportMode::Tcp => self.dial_tcp(addr).await.map(PeerLink::Tcp),
            TransportMode::Auto => match self.dial_quic(addr).await {
                Ok(conn) => Ok(PeerLink::Quic(conn)),
                Err(err) => {
                    tracing::debug!(%addr, ?err, "QUIC dial failed; falling back to TLS over TCP");
                    self.dial_tcp(addr).await.map(PeerLink::Tcp)
                }
            },
        }
    }

    async fn dial_quic(&self, addr: SocketAddr) -> Result<quinn::Connection> {
        const CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
        let conn = self
            .endpoint
            .connect_with(self.client_cfg.clone(), addr, "citizen.local")
            .map_err(ProtocolError::storage)?;
        tokio::time::timeout(CONNECT_TIMEOUT, conn)
            .await
            .map_err(|_| {
                ProtocolError::timeout(format!(
                    "QUIC connect to {addr} timed out after {CONNECT_TIMEOUT:?}"
                ))
            })?
            .map_err(ProtocolError::storage)
    }

    async fn dial_tcp(&self, addr: SocketAddr) -> Result<Arc<TcpSession>> {
        const CONNECT_TIMEOUT: StdDuration = StdDuration::from_secs(5);
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr))
            .await
            .map_err(|_| {
                ProtocolError::timeout(format!(
                    "TCP connect to {addr} timed out after {CONNECT_TIMEOUT:?}"
                ))
            })?
            .map_err(ProtocolError::storage)?;
        let server_name = ServerName::try_from("citizen.local")
            .map_err(|err| ProtocolError::storage(err.to_string()))?
            .to_owned();
        let tls = tokio::time::timeout(
            CONNECT_TIMEOUT,
            self.tls_connector.connect(server_name, stream),
        )
        .await
        .map_err(|_| {
            ProtocolError::timeout(format!("TCP TLS handshake with {addr} timed out"))
        })?
        .map_err(ProtocolError::storage)?;
        let (mut read_half, write_half) = tokio::io::split(tls);
        let tx = self.subscribers.clone();
        let admission = Arc::clone(&self.admission);
        let health = Arc::clone(&self.peer_health);
        let connections = Arc::clone(&self.connections);
        let last_inbound = Arc::clone(&self.peer_last_inbound);
        tokio::spawn(async move {
            loop {
                match read_frame(&mut read_half).await {
                    Ok(data) => match serde_json::from_slice::<WireMessage>(&data) {
                        Ok(wire) => {
                            let admitted = QuicNetwork::handle_wire(
                                wire,
                                &tx,
                                &admission,
                                &health,
                                &connections,
                                &last_inbound,
                            )
                            .await;
                            if admitted.is_none() {
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(%addr, bytes = data.len(), ?err, "tcp deserialize failed");
                        }
                    },
                    Err(_) => break,
                }
            }
        });
        Ok(Arc::new(TcpSession {
            write: tokio::sync::Mutex::new(Box::new(write_half)),
        }))
    }
}

fn load_certificate(path: &PathBuf) -> Result<CertificateDer<'static>> {
    let bytes = fs::read(path).map_err(ProtocolError::storage)?;
    Ok(CertificateDer::from(bytes))
}

fn load_private_key(path: &PathBuf) -> Result<PrivateKeyDer<'static>> {
    let bytes = fs::read(path).map_err(ProtocolError::storage)?;
    Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(bytes)))
}

/// Observers are read-only replicas: they may request history, nothing else.
fn observer_may_send(message: &ConsensusMessage) -> bool {
    matches!(message, ConsensusMessage::SyncRequest { .. })
}

#[async_trait]
impl Network for QuicNetwork {
    async fn broadcast(&self, message: ConsensusMessage) -> Result<()> {
        let peers = self.peers.read().await.clone();

        let mut targets: Vec<ValidatorId> = Vec::with_capacity(peers.len());
        let mut skipped = 0usize;
        {
            let health = self.peer_health.read().await;
            let now = Instant::now();
            for validator in peers.keys() {
                let backing_off = health
                    .get(validator)
                    .and_then(|status| status.backoff_until)
                    .is_some_and(|until| until > now);
                if backing_off {
                    skipped += 1;
                } else {
                    targets.push(validator.clone());
                }
            }
        }
        if skipped > 0 {
            tracing::debug!(
                skipped,
                delivered = targets.len(),
                "broadcast skipping peers in backoff"
            );
        }

        let handles: Vec<_> = targets
            .iter()
            .map(|validator| {
                let msg = message.clone();
                let validator = validator.clone();
                async move {
                    match tokio::time::timeout(
                        BROADCAST_PEER_TIMEOUT,
                        self.unicast(&validator, msg),
                    )
                    .await
                    {
                        Ok(Ok(())) => self.record_peer_success(&validator).await,
                        Ok(Err(err)) => {
                            self.record_peer_failure(&validator, err.to_string()).await;
                        }
                        Err(_) => {
                            self.record_peer_failure(
                                &validator,
                                format!(
                                    "broadcast timed out after {} ms",
                                    BROADCAST_PEER_TIMEOUT.as_millis()
                                ),
                            )
                            .await;
                        }
                    }
                }
            })
            .collect();
        futures::future::join_all(handles).await;
        Ok(())
    }

    async fn unicast(&self, target: &ValidatorId, message: ConsensusMessage) -> Result<()> {
        let epoch = self.admission.maybe_rotate().await;
        let wire = WireMessage {
            handshake: {
                let identity = self.admission.identity();
                let nonce = rand::rng().random();
                let timestamp_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or_default();
                let mut handshake = PeerHandshake {
                    validator_id: self.local_validator_id.clone(),
                    public_key: self.local_public_key.clone(),
                    key_epoch: epoch,
                    network_id: identity.network_id,
                    genesis_hash: identity.genesis_hash,
                    manifest_digest: identity.manifest_digest,
                    nonce,
                    timestamp_ms,
                    psk_proof: None,
                    hybrid_public_key: self
                        .local_hybrid_signing_key
                        .as_ref()
                        .map(|key| key.verifying_key().public_key_hex()),
                    hybrid_handshake_signature: None,
                    handshake_signature: String::new(),
                };
                if let Some(secret) = identity.startup_secret {
                    handshake.psk_proof = Some(derive_psk_proof(&secret, &handshake));
                }
                if let Some(signing_key) = &self.local_signing_key {
                    handshake.handshake_signature = sign_handshake(signing_key, &handshake);
                }
                if let Some(hybrid_key) = &self.local_hybrid_signing_key {
                    handshake.hybrid_handshake_signature =
                        Some(sign_handshake_hybrid(hybrid_key, &handshake));
                }
                handshake
            },
            message,
        };
        let data = serde_json::to_vec(&wire).map_err(ProtocolError::storage)?;
        if let ConsensusMessage::NewEntry(e) = &wire.message {
            tracing::info!(to = %target, entry_id = %e.entry_id, bytes = data.len(), "peer send NewEntry");
        }
        let msg_label = match &wire.message {
            ConsensusMessage::Propose(_) => "Propose",
            ConsensusMessage::PreVote { .. } => "PreVote",
            ConsensusMessage::Commit { .. } => "Commit",
            ConsensusMessage::Heartbeat { .. } => "Heartbeat",
            ConsensusMessage::SyncRequest { .. } => "SyncRequest",
            ConsensusMessage::SyncResponse { .. } => "SyncResponse",
            ConsensusMessage::NewEntry(_) => "NewEntry",
            _ => "other",
        };
        self.send_frame(target, &data).await?;
        tracing::trace!(to = %target, msg = msg_label, bytes = data.len(), "peer sent");
        Ok(())
    }

    async fn subscribe(&self) -> Result<mpsc::Receiver<ConsensusMessage>> {
        let mut rx = self.subscribers.subscribe();
        let (tx, client_rx) = mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(msg) => {
                        if tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "consensus subscriber lagged, resuming");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(client_rx)
    }

    async fn update_validator_set(&self, snapshot: ValidatorSetSnapshot) {
        self.admission.update_snapshot(snapshot).await;
    }
}

#[cfg(test)]
mod peer_health_tests {
    use super::*;
    use chrono::Utc;
    use citizen_types::{
        EpochState, ValidatorMetadata, ValidatorPerformance, ValidatorStatus,
    };
    use std::collections::BTreeMap;

    #[test]
    fn tls_provider_matches_build_feature() {
        let provider = default_crypto_provider();
        let groups: Vec<rustls::NamedGroup> =
            provider.kx_groups.iter().map(|group| group.name()).collect();
        let pq = rustls::NamedGroup::X25519MLKEM768;
        if PQ_TLS_ENABLED {
            assert_eq!(
                groups.first().copied(),
                Some(pq),
                "pq-tls builds must negotiate X25519MLKEM768 first"
            );
        } else {
            assert!(
                !groups.contains(&pq),
                "ring builds must not offer a post-quantum key exchange"
            );
        }
        assert!(groups.contains(&rustls::NamedGroup::X25519));
    }

    fn signing_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn hybrid_test_key() -> HybridSigningKey {
        HybridSigningKey::from_seeds(&"11".repeat(32), &"22".repeat(32)).expect("hybrid key")
    }

    fn ed25519_half(key: &HybridSigningKey) -> SigningKey {
        let seed = hex::decode(key.ed25519_seed_hex()).expect("ed25519 seed hex");
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&seed);
        SigningKey::from_bytes(&bytes)
    }

    fn hybrid_handshake(key: &HybridSigningKey) -> PeerHandshake {
        let mut handshake = PeerHandshake {
            validator_id: "self".to_string(),
            public_key: key.verifying_key().ed25519_public_key_hex(),
            key_epoch: 0,
            network_id: "citizen-testnet".into(),
            genesis_hash: "genesis-hash".into(),
            manifest_digest: "manifest".into(),
            nonce: 7,
            timestamp_ms: 1_700_000_000_000,
            psk_proof: None,
            hybrid_public_key: Some(key.verifying_key().public_key_hex()),
            hybrid_handshake_signature: None,
            handshake_signature: String::new(),
        };
        let payload = handshake_signing_payload(&handshake);
        handshake.handshake_signature = hex::encode(ed25519_half(key).sign(&payload).to_bytes());
        handshake.hybrid_handshake_signature = Some(sign_handshake_hybrid(key, &handshake));
        handshake
    }

    fn snapshot_requiring_hybrid_key(
        key: &HybridSigningKey,
    ) -> ValidatorSetSnapshot {
        let mut snapshot = snapshot();
        let metadata = snapshot
            .validators
            .get_mut("self")
            .expect("self validator");
        metadata.public_key = key.verifying_key().ed25519_public_key_hex();
        metadata.hybrid_public_key = Some(key.verifying_key().public_key_hex());
        snapshot
    }

    #[test]
    fn hybrid_handshake_signature_is_accepted() {
        let handshake = hybrid_handshake(&hybrid_test_key());
        assert!(verify_handshake_signature(&handshake));
    }

    #[test]
    fn hybrid_handshake_rejects_tampered_or_missing_signature() {
        let key = hybrid_test_key();

        let mut tampered = hybrid_handshake(&key);
        let mut signature = tampered
            .hybrid_handshake_signature
            .clone()
            .expect("hybrid signature");
        let replacement = if signature.ends_with('a') { "b" } else { "a" };
        signature.pop();
        signature.push_str(replacement);
        tampered.hybrid_handshake_signature = Some(signature);
        assert!(!verify_handshake_signature(&tampered));

        let mut missing = hybrid_handshake(&key);
        missing.hybrid_handshake_signature = None;
        assert!(!verify_handshake_signature(&missing));
    }

    #[test]
    fn hybrid_handshake_rejects_a_key_from_another_identity() {
        let key = hybrid_test_key();
        let other = HybridSigningKey::from_seeds(&"33".repeat(32), &"44".repeat(32))
            .expect("other hybrid key");

        // Ed25519 half and signed payload belong to `key`, hybrid key belongs to
        // `other`, so both components verify individually but the identity
        // binding check must reject the pair.
        let mut handshake = hybrid_handshake(&key);
        handshake.hybrid_public_key = Some(other.verifying_key().public_key_hex());
        let payload = handshake_signing_payload(&handshake);
        handshake.handshake_signature = hex::encode(ed25519_half(&key).sign(&payload).to_bytes());
        handshake.hybrid_handshake_signature = Some(sign_hybrid(
            &other,
            HANDSHAKE_SIGNING_DOMAIN,
            &payload,
        ));

        assert!(!verify_handshake_signature(&handshake));
    }

    #[tokio::test]
    async fn admission_requires_the_published_hybrid_key() {
        let key = hybrid_test_key();
        let admission = AdmissionControl::from_snapshot(
            snapshot_requiring_hybrid_key(&key),
            StdDuration::from_secs(3600),
            test_identity(),
        );

        let ed25519_only = PeerHandshake {
            validator_id: "self".to_string(),
            public_key: key.verifying_key().ed25519_public_key_hex(),
            key_epoch: 0,
            network_id: "citizen-testnet".into(),
            genesis_hash: "genesis-hash".into(),
            manifest_digest: "manifest".into(),
            nonce: 11,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_millis() as u64,
            psk_proof: None,
            hybrid_public_key: None,
            hybrid_handshake_signature: None,
            handshake_signature: String::new(),
        };
        let mut ed25519_only = ed25519_only;
        let payload = handshake_signing_payload(&ed25519_only);
        ed25519_only.handshake_signature =
            hex::encode(ed25519_half(&key).sign(&payload).to_bytes());

        assert_eq!(
            admission.check_handshake(&ed25519_only).await,
            Err(AdmissionRejectionReason::HybridKeyMismatch)
        );

        let mut accepted = hybrid_handshake(&key);
        accepted.nonce = 12;
        accepted.timestamp_ms = ed25519_only.timestamp_ms;
        let payload = handshake_signing_payload(&accepted);
        accepted.handshake_signature = hex::encode(ed25519_half(&key).sign(&payload).to_bytes());
        accepted.hybrid_handshake_signature = Some(sign_handshake_hybrid(&key, &accepted));

        admission
            .check_handshake(&accepted)
            .await
            .expect("matching hybrid handshake should be admitted");
    }

    fn snapshot() -> ValidatorSetSnapshot {
        let mut validators = BTreeMap::new();
        for (id, seed) in [("self", 1u8), ("dead-peer", 2u8)] {
            let key = signing_key(seed);
            validators.insert(
                id.to_string(),
                ValidatorMetadata {
                    validator_id: id.to_string(),
                    public_key: hex::encode(key.verifying_key().to_bytes()),
                    anchors: vec!["test".into()],
                    joined_at: Utc::now(),
                    status: ValidatorStatus::Active,
                    performance: ValidatorPerformance {
                        uptime_bps: 10_000,
                        missed_prevotes: 0,
                    },
                    hybrid_public_key: None,
                },
            );
        }
        ValidatorSetSnapshot {
            height: 1,
            validators,
            quorum_bps: 6667,
            epoch_state: EpochState {
                epoch: 0,
                epoch_length_blocks: 100,
                pending_replacements: Vec::new(),
                manifest_digest: "manifest".into(),
                last_seed: "genesis".into(),
            },
        }
    }

    fn test_identity() -> HandshakeIdentity {
        HandshakeIdentity {
            network_id: "citizen-testnet".into(),
            genesis_hash: "genesis-hash".into(),
            manifest_digest: "manifest".into(),
            startup_secret: None,
            max_clock_skew: StdDuration::from_secs(30),
        }
    }

    async fn network_with_unreachable_peer() -> QuicNetwork {
        let admission = Arc::new(AdmissionControl::from_snapshot(
            snapshot(),
            StdDuration::from_secs(3600),
            test_identity(),
        ));
        let mut peers = HashMap::new();
        peers.insert(
            "dead-peer".to_string(),
            "127.0.0.1:1".parse().expect("valid address"),
        );
        QuicNetwork::new(
            "127.0.0.1:0".parse().expect("valid bind address"),
            peers,
            admission,
            "self".to_string(),
            hex::encode(signing_key(1).verifying_key().to_bytes()),
            None,
            None,
            None,
            TransportMode::default(),
        )
        .await
        .expect("network should start")
    }

    #[tokio::test]
    async fn auto_transport_falls_back_to_tcp_when_quic_is_unavailable() {
        // A TLS-over-TCP listener on its own port. Nothing binds UDP on that
        // address, which is exactly the situation on networks that filter
        // QUIC, so an Auto network must fall back to TCP to reach it.
        let cert = generate_simple_self_signed(["citizen.local".into()]).expect("self-signed");
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            cert.signing_key.serialize_der(),
        ));
        let server_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(default_crypto_provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .expect("tls13")
                .with_no_client_auth()
                .with_single_cert(vec![cert_der], key_der)
                .expect("server cert"),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tcp");
        let addr = listener.local_addr().expect("local addr");
        let acceptor = TlsAcceptor::from(server_config);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut tls = acceptor.accept(stream).await.expect("tls handshake");
            read_frame(&mut tls).await.expect("frame")
        });

        let admission = Arc::new(AdmissionControl::from_snapshot(
            snapshot(),
            StdDuration::from_secs(3600),
            test_identity(),
        ));
        let mut peers = HashMap::new();
        peers.insert("tcp-only-peer".to_string(), addr);
        let network = QuicNetwork::new(
            "127.0.0.1:0".parse().expect("bind address"),
            peers,
            admission,
            "self".to_string(),
            hex::encode(signing_key(1).verifying_key().to_bytes()),
            None,
            None,
            None,
            TransportMode::Auto,
        )
        .await
        .expect("network should start");

        network
            .unicast(
                &"tcp-only-peer".to_string(),
                ConsensusMessage::Heartbeat {
                    validator: "self".to_string(),
                    observed_height: 7,
                },
            )
            .await
            .expect("unicast should reach the peer over TCP");

        let data = tokio::time::timeout(StdDuration::from_secs(15), server)
            .await
            .expect("server timed out")
            .expect("server task");
        let wire: WireMessage = serde_json::from_slice(&data).expect("wire message");
        match wire.message {
            ConsensusMessage::Heartbeat {
                observed_height, ..
            } => assert_eq!(observed_height, 7),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn broadcast_records_failure_and_backs_off() {
        let network = network_with_unreachable_peer().await;

        network
            .broadcast(ConsensusMessage::Heartbeat {
                validator: "self".to_string(),
                observed_height: 0,
            })
            .await
            .expect("broadcast should not fail");

        let health = network.peer_health_snapshot().await;
        assert_eq!(health.len(), 1);
        assert_eq!(health[0].validator_id, "dead-peer");
        assert_eq!(health[0].consecutive_failures, 1);
        assert!(health[0].in_backoff);
        assert!(health[0].last_error.is_some());

        // The peer is now in backoff, so the next broadcast skips it entirely
        // instead of paying another connection timeout.
        let started = Instant::now();
        network
            .broadcast(ConsensusMessage::Heartbeat {
                validator: "self".to_string(),
                observed_height: 1,
            })
            .await
            .expect("broadcast should not fail");
        assert!(
            started.elapsed() < BROADCAST_PEER_TIMEOUT,
            "broadcast waited for a peer that is in backoff"
        );
        assert_eq!(
            network.peer_health_snapshot().await[0].consecutive_failures,
            1
        );
    }

    #[test]
    fn observers_may_only_request_blocks() {
        assert!(observer_may_send(&ConsensusMessage::SyncRequest {
            requester: "observer".to_string(),
            from_height: 1,
            to_height: 10,
        }));
        assert!(!observer_may_send(&ConsensusMessage::Heartbeat {
            validator: "observer".to_string(),
            observed_height: 3,
        }));
        assert!(!observer_may_send(&ConsensusMessage::PreVote {
            height: 1,
            validator: "observer".to_string(),
            hash: "h".to_string(),
            signature: "s".to_string(),
            commit_signature: None,
        }));
    }

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(peer_backoff(1), StdDuration::from_secs(2));
        assert_eq!(peer_backoff(2), StdDuration::from_secs(4));
        assert_eq!(peer_backoff(3), StdDuration::from_secs(8));
        assert_eq!(peer_backoff(4), PEER_BACKOFF_MAX);
        assert_eq!(peer_backoff(50), PEER_BACKOFF_MAX);
        assert!(PEER_BACKOFF_MAX <= StdDuration::from_secs(10));
    }
}
