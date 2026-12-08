use citizen_crypto::quorum_threshold;
use citizen_storage::LedgerStorage;
use citizen_crypto::{
    governance_vote_message, parse_signature_for_scheme, parse_verifying_key,
    split_signature_scheme, verify_signature, SignatureScheme, VOTE_SIGNING_DOMAIN_V2,
};
use citizen_pqsign::{verify_hybrid, HybridVerifyingKey};
use citizen_types::{
    GovernanceProposal, GovernanceVote, NamespaceDescriptor, NamespaceRuleset, ProtocolError,
    ValidatorMetadata, ValidatorSetSnapshot, VoteChoice,
};
use parking_lot::RwLock;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tracing::{debug, info};

pub type Result<T> = std::result::Result<T, ProtocolError>;

#[derive(Clone, Debug)]
pub enum GovernanceDecision {
    Pending,
    Approved,
    Rejected,
    FailedQuorum,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NamespaceDecision {
    ReuseExisting {
        namespace: String,
        version: u32,
    },
    RequiresGovernance {
        namespace: String,
        previous_version: Option<u32>,
        proposed_version: u32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct NamespaceReadiness {
    pub validator_rules: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespaceTestReport {
    pub schema_failures: bool,
    pub duplicate_rejections: bool,
    pub replay_rejections: bool,
    pub writer_bypass_rejections: bool,
}

impl NamespaceTestReport {
    pub fn all_passed(&self) -> bool {
        self.schema_failures
            && self.duplicate_rejections
            && self.replay_rejections
            && self.writer_bypass_rejections
    }
}

pub struct GovernanceEngine<S: LedgerStorage + 'static> {
    storage: Arc<S>,
    quorum_bps: u32,
    votes: RwLock<BTreeMap<String, BTreeMap<String, VoteChoice>>>,
}

fn verify_vote_signature(vote: &GovernanceVote, validator: &ValidatorMetadata) -> Result<()> {
    let (scheme, signature_payload) =
        split_signature_scheme(&vote.signature).map_err(|err| {
            ProtocolError::GovernanceError(format!(
                "invalid vote signature encoding for {}: {err}",
                vote.validator
            ))
        })?;
    let message = governance_vote_message(vote);
    match scheme {
        SignatureScheme::Ed25519 => {
            let verifying_key = parse_verifying_key(&validator.public_key).map_err(|err| {
                ProtocolError::GovernanceError(format!(
                    "invalid validator public key for {}: {err}",
                    vote.validator
                ))
            })?;
            let signature =
                parse_signature_for_scheme(SignatureScheme::Ed25519, signature_payload).map_err(
                    |err| {
                        ProtocolError::GovernanceError(format!(
                            "invalid vote signature for {}: {err}",
                            vote.validator
                        ))
                    },
                )?;
            if !verify_signature(&verifying_key, message.as_bytes(), &signature) {
                return Err(ProtocolError::GovernanceError(format!(
                    "vote signature verification failed for {}",
                    vote.validator
                )));
            }
        }
        SignatureScheme::HybridEd25519MlDsa65 => {
            let hybrid_public_key = validator.hybrid_public_key.as_deref().ok_or_else(|| {
                ProtocolError::GovernanceError(format!(
                    "vote signature scheme {} requires a hybrid public key for {}",
                    scheme.as_label(),
                    vote.validator
                ))
            })?;
            let verifying_key = HybridVerifyingKey::from_public_key_hex(hybrid_public_key)
                .map_err(|err| {
                    ProtocolError::GovernanceError(format!(
                        "invalid hybrid validator public key for {}: {err}",
                        vote.validator
                    ))
                })?;
            verify_hybrid(
                &verifying_key,
                VOTE_SIGNING_DOMAIN_V2,
                message.as_bytes(),
                &vote.signature,
            )
            .map_err(|err| {
                ProtocolError::GovernanceError(format!(
                    "vote signature verification failed for {}: {err}",
                    vote.validator
                ))
            })?;
        }
        SignatureScheme::SlhDsa128s => {
            return Err(ProtocolError::GovernanceError(format!(
                "vote signature scheme {} is not supported for governance votes",
                scheme.as_label()
            )));
        }
    }
    Ok(())
}

impl<S: LedgerStorage + 'static> GovernanceEngine<S> {
    pub fn new(storage: Arc<S>, quorum_bps: u32) -> Self {
        Self {
            storage,
            quorum_bps,
            votes: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn submit_proposal(&self, proposal: GovernanceProposal) -> Result<()> {
        debug!(id = %proposal.proposal_id, "tracking governance proposal");
        self.storage.track_governance_proposal(proposal)
    }

    pub fn cast_vote(
        &self,
        validator_set: &ValidatorSetSnapshot,
        vote: GovernanceVote,
    ) -> Result<GovernanceDecision> {
        let validator_metadata = validator_set.validators.get(&vote.validator).ok_or_else(|| {
            ProtocolError::GovernanceError(format!(
                "validator {} not in active set",
                vote.validator
            ))
        })?;
        if vote.signature.is_empty() {
            return Err(ProtocolError::GovernanceError(
                "vote signature must not be empty".into(),
            ));
        }
        verify_vote_signature(&vote, validator_metadata)?;
        {
            let mut guard = self.votes.write();
            guard
                .entry(vote.proposal_id.clone())
                .or_default()
                .insert(vote.validator.clone(), vote.vote.clone());
        }
        self.evaluate(validator_set, &vote.proposal_id)
    }

    pub fn evaluate(
        &self,
        validator_set: &ValidatorSetSnapshot,
        proposal_id: &str,
    ) -> Result<GovernanceDecision> {
        let votes = self
            .votes
            .read()
            .get(proposal_id)
            .cloned()
            .unwrap_or_default();
        let quorum = quorum_threshold(validator_set.validators.len(), self.quorum_bps);
        if votes.len() < quorum {
            return Ok(GovernanceDecision::Pending);
        }
        let approvals = votes
            .values()
            .filter(|choice| matches!(choice, VoteChoice::Yes))
            .count();
        if approvals >= quorum {
            info!(proposal_id, approvals, quorum, "proposal approved");
            Ok(GovernanceDecision::Approved)
        } else {
            info!(proposal_id, approvals, quorum, "proposal rejected");
            Ok(GovernanceDecision::Rejected)
        }
    }

    pub fn decide_namespace_path(
        &self,
        existing: &[NamespaceDescriptor],
        proposed: &NamespaceRuleset,
    ) -> NamespaceDecision {
        let latest = existing
            .iter()
            .filter(|descriptor| descriptor.namespace == proposed.descriptor.namespace)
            .max_by_key(|descriptor| descriptor.version);

        match latest {
            Some(current)
                if current.rules_hash == proposed.descriptor.rules_hash
                    && current.version == proposed.descriptor.version =>
            {
                NamespaceDecision::ReuseExisting {
                    namespace: current.namespace.clone(),
                    version: current.version,
                }
            }
            Some(current) => NamespaceDecision::RequiresGovernance {
                namespace: proposed.descriptor.namespace.clone(),
                previous_version: Some(current.version),
                proposed_version: proposed.descriptor.version,
            },
            None => NamespaceDecision::RequiresGovernance {
                namespace: proposed.descriptor.namespace.clone(),
                previous_version: None,
                proposed_version: proposed.descriptor.version,
            },
        }
    }

    pub fn validate_namespace_activation(
        &self,
        validator_set: &ValidatorSetSnapshot,
        proposed: &NamespaceRuleset,
        readiness: &NamespaceReadiness,
        test_report: &NamespaceTestReport,
    ) -> Result<()> {
        if !test_report.all_passed() {
            return Err(ProtocolError::GovernanceError(
                "namespace activation blocked: mandatory adversarial tests have not all passed"
                    .into(),
            ));
        }

        let required_rules: BTreeSet<String> = proposed
            .validators
            .iter()
            .map(|rule| rule.name.clone())
            .collect();

        for validator_id in validator_set.validators.keys() {
            let Some(supported_rules) = readiness.validator_rules.get(validator_id) else {
                return Err(ProtocolError::GovernanceError(format!(
                    "namespace activation blocked: validator {} missing readiness attestation",
                    validator_id
                )));
            };
            let missing: Vec<String> = required_rules
                .difference(supported_rules)
                .cloned()
                .collect();
            if !missing.is_empty() {
                return Err(ProtocolError::GovernanceError(format!(
                    "namespace activation blocked: validator {} missing handlers for rules {:?}",
                    validator_id, missing
                )));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{GovernanceEngine, NamespaceDecision, NamespaceReadiness, NamespaceTestReport};
    use citizen_crypto::{
        governance_vote_message, sign_message, verifying_key_to_string, ValidatorKeypair,
        VOTE_SIGNING_DOMAIN_V2,
    };
    use citizen_pqsign::{sign_hybrid, HybridSigningKey, PREVOTE_SIGNING_DOMAIN};
    use citizen_storage::MemoryStorage;
    use citizen_types::{
        EpochState, GovernanceVote, NamespaceDescriptor, NamespaceRule, NamespaceRuleset,
        ValidatorMetadata, ValidatorPerformance, ValidatorSetSnapshot, ValidatorStatus,
        VoteChoice,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    fn engine() -> GovernanceEngine<MemoryStorage> {
        GovernanceEngine::new(Arc::new(MemoryStorage::new()), 6_667)
    }

    fn proposed_ruleset() -> NamespaceRuleset {
        NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "audit.procurement".into(),
                version: 2,
                rules_hash: "sha256:new".into(),
                governed_by: "governance".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![
                NamespaceRule {
                    name: "require_signature".into(),
                    config: serde_json::json!({}),
                },
                NamespaceRule {
                    name: "require_region".into(),
                    config: serde_json::json!({"allowed":["eu-west"]}),
                },
            ],
        }
    }

    fn validator_snapshot() -> ValidatorSetSnapshot {
        let mut validators = BTreeMap::new();
        validators.insert(
            "validator-a".into(),
            ValidatorMetadata {
                validator_id: "validator-a".into(),
                public_key: "pk-a".into(),
                anchors: vec!["anchor-a".into()],
                joined_at: chrono::Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key: None,
            },
        );
        validators.insert(
            "validator-b".into(),
            ValidatorMetadata {
                validator_id: "validator-b".into(),
                public_key: "pk-b".into(),
                anchors: vec!["anchor-b".into()],
                joined_at: chrono::Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key: None,
            },
        );
        ValidatorSetSnapshot {
            height: 10,
            validators,
            quorum_bps: 6_667,
            epoch_state: EpochState {
                epoch: 0,
                epoch_length_blocks: 100,
                pending_replacements: Vec::new(),
                manifest_digest: "manifest-digest".into(),
                last_seed: "genesis".into(),
            },
        }
    }

    fn snapshot_with_signing_keys() -> (ValidatorSetSnapshot, ValidatorKeypair, ValidatorKeypair) {
        let keypair_a = ValidatorKeypair::generate("validator-a".into());
        let keypair_b = ValidatorKeypair::generate("validator-b".into());
        let mut validators = BTreeMap::new();
        validators.insert(
            "validator-a".into(),
            ValidatorMetadata {
                validator_id: "validator-a".into(),
                public_key: verifying_key_to_string(keypair_a.verifying_key()),
                anchors: vec!["anchor-a".into()],
                joined_at: chrono::Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key: None,
            },
        );
        validators.insert(
            "validator-b".into(),
            ValidatorMetadata {
                validator_id: "validator-b".into(),
                public_key: verifying_key_to_string(keypair_b.verifying_key()),
                anchors: vec!["anchor-b".into()],
                joined_at: chrono::Utc::now(),
                status: ValidatorStatus::Active,
                performance: ValidatorPerformance {
                    uptime_bps: 10_000,
                    missed_prevotes: 0,
                },
                hybrid_public_key: None,
            },
        );
        (
            ValidatorSetSnapshot {
                height: 10,
                validators,
                quorum_bps: 6_667,
                epoch_state: EpochState {
                    epoch: 0,
                    epoch_length_blocks: 100,
                    pending_replacements: Vec::new(),
                    manifest_digest: "manifest-digest".into(),
                    last_seed: "genesis".into(),
                },
            },
            keypair_a,
            keypair_b,
        )
    }

    fn vote_for(proposal_id: &str, validator: &str, choice: VoteChoice) -> GovernanceVote {
        GovernanceVote {
            proposal_id: proposal_id.to_string(),
            validator: validator.to_string(),
            vote: choice,
            signature: String::new(),
            cast_at: chrono::Utc::now(),
        }
    }

    fn sign_vote(vote: &mut GovernanceVote, keypair: &ValidatorKeypair) {
        let message = governance_vote_message(vote);
        let signature = sign_message(keypair, message.as_bytes());
        vote.signature = format!("ed25519:{}", hex::encode(signature.to_bytes()));
    }

    fn snapshot_with_hybrid_key() -> (ValidatorSetSnapshot, HybridSigningKey) {
        let (mut snapshot, _, _) = snapshot_with_signing_keys();
        let hybrid = HybridSigningKey::generate();
        if let Some(metadata) = snapshot.validators.get_mut("validator-a") {
            metadata.hybrid_public_key = Some(hybrid.verifying_key().public_key_hex());
        }
        (snapshot, hybrid)
    }

    fn sign_vote_hybrid(vote: &mut GovernanceVote, key: &HybridSigningKey) {
        let message = governance_vote_message(vote);
        vote.signature = sign_hybrid(key, VOTE_SIGNING_DOMAIN_V2, message.as_bytes());
    }

    #[test]
    fn cast_vote_accepts_valid_ed25519_signature() {
        let (snapshot, keypair_a, _) = snapshot_with_signing_keys();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        sign_vote(&mut vote, &keypair_a);

        engine()
            .cast_vote(&snapshot, vote)
            .expect("valid vote signature should be accepted");
    }

    #[test]
    fn cast_vote_rejects_tampered_vote() {
        let (snapshot, keypair_a, _) = snapshot_with_signing_keys();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        sign_vote(&mut vote, &keypair_a);
        vote.vote = VoteChoice::No;

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("tampered vote must be rejected");
        assert!(err
            .to_string()
            .contains("vote signature verification failed"));
    }

    #[test]
    fn cast_vote_rejects_signature_from_another_validator() {
        let (snapshot, keypair_a, keypair_b) = snapshot_with_signing_keys();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Abstain);
        sign_vote(&mut vote, &keypair_b);

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("vote signed by another validator must be rejected");
        assert!(err
            .to_string()
            .contains("vote signature verification failed"));
    }

    #[test]
    fn cast_vote_accepts_hybrid_signature_when_validator_carries_hybrid_key() {
        let (snapshot, hybrid) = snapshot_with_hybrid_key();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        sign_vote_hybrid(&mut vote, &hybrid);

        engine()
            .cast_vote(&snapshot, vote)
            .expect("hybrid vote signature should be accepted");
    }

    #[test]
    fn cast_vote_rejects_tampered_hybrid_vote() {
        let (snapshot, hybrid) = snapshot_with_hybrid_key();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        sign_vote_hybrid(&mut vote, &hybrid);
        vote.vote = VoteChoice::No;

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("tampered hybrid vote must be rejected");
        assert!(err
            .to_string()
            .contains("vote signature verification failed"));
    }

    #[test]
    fn cast_vote_rejects_hybrid_vote_signed_for_another_domain() {
        let (snapshot, hybrid) = snapshot_with_hybrid_key();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        let message = governance_vote_message(&vote);
        vote.signature = sign_hybrid(&hybrid, PREVOTE_SIGNING_DOMAIN, message.as_bytes());

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("a prevote-domain signature must not verify as a vote");
        assert!(err
            .to_string()
            .contains("vote signature verification failed"));
    }

    #[test]
    fn cast_vote_rejects_hybrid_signature_without_hybrid_validator_keys() {
        let (snapshot, _, _) = snapshot_with_signing_keys();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        vote.signature = format!("hybrid-ed25519-mldsa65:{}", "00".repeat(3373));

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("hybrid votes need a hybrid validator key");
        assert!(err.to_string().contains("requires a hybrid public key"));
    }

    #[test]
    fn cast_vote_rejects_unknown_signature_scheme() {
        let (snapshot, _, _) = snapshot_with_signing_keys();
        let mut vote = vote_for("proposal-1", "validator-a", VoteChoice::Yes);
        vote.signature = format!("rsa-3072:{}", "00".repeat(64));

        let err = engine()
            .cast_vote(&snapshot, vote)
            .expect_err("unknown scheme labels must fail closed");
        assert!(err
            .to_string()
            .contains("unsupported signature scheme label"));
    }

    #[test]
    fn namespace_decision_prefers_reuse_for_identical_ruleset() {
        let engine = engine();
        let proposed = proposed_ruleset();
        let existing = vec![NamespaceDescriptor {
            namespace: proposed.descriptor.namespace.clone(),
            version: proposed.descriptor.version,
            rules_hash: proposed.descriptor.rules_hash.clone(),
            governed_by: "governance".into(),
        }];

        let decision = engine.decide_namespace_path(&existing, &proposed);
        assert_eq!(
            decision,
            NamespaceDecision::ReuseExisting {
                namespace: "audit.procurement".into(),
                version: 2
            }
        );
    }

    #[test]
    fn namespace_activation_requires_full_validator_readiness() {
        let engine = engine();
        let proposed = proposed_ruleset();
        let validators = validator_snapshot();
        let mut readiness = NamespaceReadiness::default();
        readiness.validator_rules.insert(
            "validator-a".into(),
            ["require_signature", "require_region"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        );

        let test_report = NamespaceTestReport {
            schema_failures: true,
            duplicate_rejections: true,
            replay_rejections: true,
            writer_bypass_rejections: true,
        };

        let err = engine
            .validate_namespace_activation(&validators, &proposed, &readiness, &test_report)
            .expect_err("activation must fail when any validator lacks readiness");
        assert!(err
            .to_string()
            .contains("validator validator-b missing readiness attestation"));
    }

    #[test]
    fn namespace_activation_requires_mandatory_tests() {
        let engine = engine();
        let proposed = proposed_ruleset();
        let validators = validator_snapshot();
        let mut readiness = NamespaceReadiness::default();
        for validator_id in validators.validators.keys() {
            readiness.validator_rules.insert(
                validator_id.clone(),
                ["require_signature", "require_region"]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            );
        }

        let test_report = NamespaceTestReport {
            schema_failures: true,
            duplicate_rejections: true,
            replay_rejections: false,
            writer_bypass_rejections: true,
        };

        let err = engine
            .validate_namespace_activation(&validators, &proposed, &readiness, &test_report)
            .expect_err("activation must fail if adversarial tests are incomplete");
        assert!(err.to_string().contains("mandatory adversarial tests"));
    }
}
