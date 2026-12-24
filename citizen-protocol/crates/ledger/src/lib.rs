use citizen_crypto::{
    entry_signing_message, governance_vote_message, hash_block_header, parse_signature_for_scheme,
    parse_verifying_key, quorum_threshold, split_signature_scheme, verify_commit_proof,
    verify_signature, KeyRegistry, SignatureScheme, ENTRY_SIGNING_DOMAIN_V2,
    VOTE_SIGNING_DOMAIN_V2,
};
use citizen_pqsign::{
    checkpoint_anchor_message, verify_hybrid, verify_slhdsa, HybridVerifyingKey,
    SlhDsaVerifyingKey, SLH_DSA_SIGNING_DOMAIN,
};
use citizen_execution::{ExecutionConfig, ExecutionEngine, ExecutionError, ExecutionResult, WasmHost};
use citizen_storage::{LedgerStorage, MemoryStorage};
use citizen_types::{
    Block, GovernanceAction, GovernanceCancelPayload, GovernanceProposePayload, GovernanceProposal,
    GovernanceVote, GovernanceVoteEntryPayload, LedgerEntry, NamespaceId, NamespaceRuleset,
    PrivacyMode, ProtocolError, ValidatorId, ValidatorMetadata, ValidatorSetSnapshot,
    ValidatorStatus, VoteChoice,
};
use ed25519_dalek::Signature;
use parking_lot::RwLock;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use tracing::debug;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, ProtocolError>;
type RuleHandler<S> = dyn Fn(&Ledger<S>, &LedgerEntry, &Value) -> Result<()> + Send + Sync;

/// Namespace that carries governance proposals and votes as ordinary ledger
/// entries. Activation is derived from committed entries, so every node that
/// replays the chain reaches the same namespace map.
pub const GOVERNANCE_VOTE_NAMESPACE: &str = "governance.vote";
/// Proposal actions are the only ones this namespace accepts.
const GOVERNANCE_PROPOSE_ACTION: &str = "PROPOSE";
const GOVERNANCE_VOTE_ACTION: &str = "VOTE";
const GOVERNANCE_CANCEL_ACTION: &str = "CANCEL";

enum ResolvedSubmissionKey {
    Ed25519(ed25519_dalek::VerifyingKey),
    Hybrid(HybridVerifyingKey),
}

pub struct Ledger<S: LedgerStorage + 'static> {
    storage: Arc<S>,
    namespace_rules: RwLock<HashMap<NamespaceId, NamespaceRuleset>>,
    key_registry: KeyRegistry,
    custom_rule_handlers: RwLock<HashMap<String, Arc<RuleHandler<S>>>>,
    wasm_engine: Option<Arc<ExecutionEngine>>,
}

/// Voter enrolment recorded by a registrar in `civic.registry`. Attested
/// enrolment is the alternative to document-based KYC: a registrar who has seen
/// the person attests the DID, the jurisdiction, and a reference to the person,
/// and the wallet can vote without ever submitting identity documents.
#[derive(Default, Clone)]
struct VoterRegistration {
    jurisdiction: Vec<String>,
    person_ref: Option<String>,
}

impl<S: LedgerStorage + 'static> Ledger<S> {
    pub fn new(storage: Arc<S>, key_registry: KeyRegistry) -> Self {
        Self {
            storage,
            namespace_rules: RwLock::new(HashMap::new()),
            key_registry,
            custom_rule_handlers: RwLock::new(HashMap::new()),
            wasm_engine: None,
        }
    }

    /// Enable WASM execution in this ledger. Module execution will be handled
    /// by the provided engine with the given configuration.
    pub fn enable_wasm_execution(&mut self, config: ExecutionConfig) -> Result<()> {
        let engine = ExecutionEngine::new(config)
            .map_err(|e| ProtocolError::ValidationFailed(format!("wasm engine init: {e}")))?;
        self.wasm_engine = Some(Arc::new(engine));
        Ok(())
    }

    pub fn register_rule_handler<F>(&self, rule_name: impl Into<String>, handler: F)
    where
        F: Fn(&Ledger<S>, &LedgerEntry, &Value) -> Result<()> + Send + Sync + 'static,
    {
        self.custom_rule_handlers
            .write()
            .insert(rule_name.into(), Arc::new(handler));
    }

    pub fn bootstrap_namespaces(&self, namespaces: Vec<NamespaceRuleset>) {
        let mut guard = self.namespace_rules.write();
        for ruleset in namespaces {
            guard.insert(ruleset.descriptor.namespace.clone(), ruleset);
        }
    }

    pub fn namespace_ruleset(&self, namespace: &str) -> Option<NamespaceRuleset> {
        self.namespace_rules.read().get(namespace).cloned()
    }

    /// Every namespace this ledger was configured with, sorted for determinism.
    pub fn namespace_ids(&self) -> Vec<NamespaceId> {
        let mut ids: Vec<NamespaceId> = self.namespace_rules.read().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Register a validator verifying key so commit proofs can be verified
    /// before (or without) a validator-set snapshot being present locally.
    pub fn register_validator_key(&self, validator_id: ValidatorId, public_key: &str) -> Result<()> {
        let key = parse_verifying_key(public_key)?;
        self.key_registry.insert(validator_id, key);
        Ok(())
    }

    pub fn register_hybrid_validator_key(
        &self,
        validator_id: ValidatorId,
        hybrid_public_key: &str,
    ) -> Result<()> {
        let hybrid_key = HybridVerifyingKey::from_public_key_hex(hybrid_public_key).map_err(|err| {
            ProtocolError::ValidationFailed(format!(
                "invalid hybrid validator public key for {validator_id}: {err}"
            ))
        })?;
        self.key_registry.insert_hybrid(validator_id, hybrid_key);
        Ok(())
    }

    pub fn key_registry(&self) -> &KeyRegistry {
        &self.key_registry
    }

    pub fn apply_block(&self, block: Block) -> Result<()> {
        self.validate_block(&block)?;
        for entry in &block.entries {
            self.apply_entry_inner(entry.clone(), true)?;
        }
        self.storage.store_block(block)?;
        Ok(())
    }

    pub fn validate_block(&self, block: &Block) -> Result<()> {
        let header_hash = hash_block_header(&block.header);
        debug!(height = block.header.height, hash = %header_hash, "validating block");
        if block.header.height > 0 {
            let previous_height = block.header.height - 1;
            let previous = self.storage.get_block(previous_height)?.ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "cannot validate block at height {}: predecessor at height {} is missing",
                    block.header.height, previous_height
                ))
            })?;
            let expected_prev_hash = hash_block_header(&previous.header);
            if block.header.prev_hash != expected_prev_hash {
                return Err(ProtocolError::ConsensusViolation(format!(
                    "prev_hash mismatch at height {}: expected {}, got {}",
                    block.header.height, expected_prev_hash, block.header.prev_hash
                )));
            }
        }
        verify_commit_proof(
            &self.key_registry,
            &block.header,
            &block.header.commit_proof,
        )?;
        for entry in &block.entries {
            self.validate_entry(entry)?;
        }
        Ok(())
    }

    fn validate_entry(&self, entry: &LedgerEntry) -> Result<()> {
        let rules_guard = self.namespace_rules.read();
        let ruleset = rules_guard
            .get(&entry.namespace)
            .ok_or_else(|| ProtocolError::InvalidNamespace(entry.namespace.clone()))?;
        if !ruleset.writers.is_empty() && !ruleset.writers.contains(&entry.author) {
            return Err(ProtocolError::ValidationFailed(format!(
                "author {} is not permitted for namespace {}",
                entry.author, entry.namespace
            )));
        }
        for rule in &ruleset.validators {
            self.validate_rule(entry, &rule.name, &rule.config)?;
        }
        if entry.namespace == GOVERNANCE_VOTE_NAMESPACE {
            self.validate_governance_entry(entry)?;
        }
        self.validate_privacy_flag_guards(entry)?;
        Ok(())
    }

    fn validate_privacy_flag_guards(&self, entry: &LedgerEntry) -> Result<()> {
        if !entry.privacy_flag {
            return Ok(());
        }

        if entry.privacy_mode == PrivacyMode::None {
            return Err(ProtocolError::ValidationFailed(
                "code=PRIVACY_MODE_REQUIRED summary='privacy_flag=true requires encrypted privacy_mode' details='privacy_mode=none is incompatible with privacy_flag=true' guidance='Set privacy_mode to passphrase or hybrid and include required encryption fields.'".into(),
            ));
        }

        if Self::looks_like_email(entry.object_id.as_str()) {
            return Err(ProtocolError::ValidationFailed(format!(
                "code=PRIVACY_OBJECT_ID_PII summary='object_id appears to contain direct PII while privacy_flag=true' details='object_id={}' guidance='Use a non-PII object identifier (for example, a commitment-derived alias or opaque UUID).'",
                entry.object_id
            )));
        }

        let pii_payload_fields = [
            "email",
            "country",
            "fullName",
            "institution",
            "missionNeed",
            "firstName",
            "lastName",
            "phone",
            "address",
        ];
        let leaking_fields: Vec<&str> = pii_payload_fields
            .iter()
            .copied()
            .filter(|field| entry.payload.get(field).is_some())
            .collect();
        if !leaking_fields.is_empty() {
            return Err(ProtocolError::ValidationFailed(format!(
                "code=PRIVACY_PAYLOAD_PII summary='payload contains cleartext sensitive fields while privacy_flag=true' details='fields={}' guidance='Remove these fields from cleartext payload and keep them only inside encrypted ciphertext referenced by payload_commitment.'",
                leaking_fields.join(",")
            )));
        }

        Ok(())
    }

    fn looks_like_email(value: &str) -> bool {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.contains(' ') {
            return false;
        }
        let mut parts = trimmed.split('@');
        let local = parts.next().unwrap_or_default();
        let domain = parts.next().unwrap_or_default();
        parts.next().is_none() && !local.is_empty() && domain.contains('.')
    }

    fn validate_rule(&self, entry: &LedgerEntry, rule_name: &str, config: &Value) -> Result<()> {
        match rule_name {
            "require_signature" => self.require_signature(entry),
            "require_signature_scheme" => self.require_signature_scheme(entry, config),
            // Backwards-compatible alias for existing configs.
            "prevent_double_transfer" => {
                self.unique_by_field(entry, &Value::String("object_id".into()))
            }
            "unique_by_field" => self.unique_by_field(entry, config),
            "require_payload_fields" => self.require_payload_fields(entry, config),
            "allowed_actions" => self.allowed_actions(entry, config),
            "consent_policy" => self.consent_policy(entry, config),
            "author_matches_object_id" => self.author_matches_object_id(entry),
            "builder_credit_policy" => self.builder_credit_policy(entry, config),
            "envelope_multisig_policy" => self.envelope_multisig_policy(entry, config),
            "privacy_policy" => self.privacy_policy(entry, config),
            "asset_control_policy" => self.asset_control_policy(entry, config),
            "ctzn_citizenship_policy" => self.ctzn_citizenship_policy(entry, config),
            "civic_voting_policy" => self.civic_voting_policy(entry, config),
            "election_ballot_policy" => self.election_ballot_policy(entry, config),
            "election_race_policy" => self.election_race_policy(entry, config),
            "kyc_verification_policy" => self.kyc_verification_policy(entry, config),
            "admin_assignment_policy" => self.admin_assignment_policy(entry, config),
            "civic_admin_gate" => self.civic_admin_gate(entry, config),
            "voter_registration_policy" => self.voter_registration_policy(entry, config),
            "voter_jurisdiction_policy" => self.voter_jurisdiction_policy(entry, config),
            "wasm_runtime_policy" => self.wasm_runtime_policy(entry, config),
            "checkpoint_anchor_policy" => self.checkpoint_anchor_policy(entry, config),
            "interop_adapter_policy" => self.interop_adapter_policy(entry, config),
            // Off-chain encrypted file policy is enforced at the API edge
            // (size/mime/encryption-mode/action gates on the files endpoints).
            // The ledger arm exists so namespace rulesets can carry the policy
            // without failing validation on unrelated entries.
            "offchain_encrypted_file_policy" => Ok(()),
            "rate_limit_policy" => self.rate_limit_policy(entry, config),
            _ => {
                let handler = self
                    .custom_rule_handlers
                    .read()
                    .get(rule_name)
                    .cloned()
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(format!(
                            "unknown namespace rule '{rule_name}' for namespace {}",
                            entry.namespace
                        ))
                    })?;
                handler(self, entry, config)
            }
        }
    }

    fn require_signature(&self, entry: &LedgerEntry) -> Result<()> {
        if entry.signature.is_empty() {
            return Err(ProtocolError::ValidationFailed(
                "missing entry signature".into(),
            ));
        }
        Ok(())
    }

    fn unique_by_field(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let field_path = if let Some(path) = config.as_str() {
            path
        } else {
            config
                .get("field_path")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "unique_by_field requires a string config or { field_path }".into(),
                    )
                })?
        };
        let object_value = self.extract_field(entry, field_path)?;
        let entries = self.storage.namespace_entries(&entry.namespace)?;
        for existing in entries.iter() {
            let existing_value = self.extract_field(existing, field_path)?;
            if existing_value == object_value && existing.entry_id != entry.entry_id {
                return Err(ProtocolError::ValidationFailed(format!(
                    "field '{field_path}' value '{object_value}' already exists in namespace {}",
                    entry.namespace
                )));
            }
        }
        Ok(())
    }

    fn require_payload_fields(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let fields = config
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "require_payload_fields requires { fields: [..] } config".into(),
                )
            })?;
        for field in fields {
            let field_name = field.as_str().ok_or_else(|| {
                ProtocolError::ValidationFailed("payload field names must be strings".into())
            })?;
            if Self::payload_field_value(&entry.payload, field_name).is_none() {
                return Err(ProtocolError::ValidationFailed(format!(
                    "payload field '{field_name}' is required for namespace {}",
                    entry.namespace
                )));
            }
        }
        Ok(())
    }

    fn payload_field_value<'a>(payload: &'a Value, field_path: &str) -> Option<&'a Value> {
        if field_path.is_empty() {
            return None;
        }

        let mut current = payload;
        for segment in field_path.split('.') {
            current = current.get(segment)?;
        }
        Some(current)
    }

    fn allowed_actions(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let actions = config
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "allowed_actions requires { actions: [..] } config".into(),
                )
            })?;
        if actions
            .iter()
            .any(|action| action.as_str() == Some(entry.action.as_str()))
        {
            Ok(())
        } else {
            Err(ProtocolError::ValidationFailed(format!(
                "action '{}' is not allowed for namespace {}",
                entry.action, entry.namespace
            )))
        }
    }

    fn consent_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let required_fields = config
            .get("required_fields")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "consent_policy requires { required_fields: [..], max_ttl_secs } config".into(),
                )
            })?;
        for field in required_fields {
            let Some(field_name) = field.as_str() else {
                return Err(ProtocolError::ValidationFailed(
                    "consent_policy required_fields must be strings".into(),
                ));
            };
            if entry.payload.get(field_name).is_none() {
                return Err(ProtocolError::ValidationFailed(format!(
                    "consent receipt is missing required payload field '{field_name}'"
                )));
            }
        }

        let expires_at = entry
            .payload
            .get("expires_at")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "consent receipt requires numeric payload.expires_at".into(),
                )
            })?;
        let max_ttl_secs = config
            .get("max_ttl_secs")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed("consent_policy requires max_ttl_secs".into())
            })?;
        let ttl = expires_at - entry.timestamp;
        if ttl <= 0 {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt expires_at must be in the future".into(),
            ));
        }
        if ttl > max_ttl_secs {
            return Err(ProtocolError::ValidationFailed(format!(
                "consent receipt ttl {}s exceeds allowed {}s",
                ttl, max_ttl_secs
            )));
        }
        Ok(())
    }

    fn author_matches_object_id(&self, entry: &LedgerEntry) -> Result<()> {
        if entry.author != entry.object_id {
            return Err(ProtocolError::ValidationFailed(format!(
                "author {} must match object_id {}",
                entry.author, entry.object_id
            )));
        }
        Ok(())
    }

    fn builder_credit_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let amount = entry
            .payload
            .get("amount")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "builder credit entries require numeric payload.amount".into(),
                )
            })?;
        if amount == 0 {
            return Err(ProtocolError::ValidationFailed(
                "builder credit payload.amount must be greater than zero".into(),
            ));
        }

        if entry.action == "TRANSFER_CREDITS" || entry.payload.get("to_builder").is_some() {
            return Err(ProtocolError::ValidationFailed(
                "builder fee credits are non-transferable".into(),
            ));
        }

        if entry.action == "CREDIT_GRANT" {
            return Err(ProtocolError::ValidationFailed(
                "builder credit grants must use MULTISIG_CREDIT_GRANT or PROGRAMMABLE_CREDIT_GRANT action".into(),
            ));
        }

        if entry.action == "MULTISIG_CREDIT_GRANT" || entry.action == "PROGRAMMABLE_CREDIT_GRANT" {
            let required_approvals = config
                .get("required_grant_approvals")
                .and_then(Value::as_u64)
                .unwrap_or(3) as usize;
            let approvers = config
                .get("grant_approvers")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "builder credit policy requires grant_approvers for credit grant actions"
                            .into(),
                    )
                })?;
            let mut allowed_approvers: HashMap<String, String> = HashMap::new();
            for approver in approvers {
                let config_entry = approver.as_object().ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "grant_approvers entries must be objects containing id and public_key"
                            .into(),
                    )
                })?;
                let approver_id =
                    config_entry
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ProtocolError::ValidationFailed(
                                "grant_approvers entries require string id".into(),
                            )
                        })?;
                let approver_public_key = config_entry
                    .get("public_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "grant_approvers entries require string public_key".into(),
                        )
                    })?;
                parse_verifying_key(approver_public_key).map_err(|err| {
                    ProtocolError::ValidationFailed(format!(
                        "invalid grant_approvers public_key for {approver_id}: {err}"
                    ))
                })?;
                if allowed_approvers
                    .insert(approver_id.to_string(), approver_public_key.to_string())
                    .is_some()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "grant_approvers entries must be unique by id".into(),
                    ));
                }
            }
            if allowed_approvers.is_empty() {
                return Err(ProtocolError::ValidationFailed(
                    "builder credit policy grant_approvers cannot be empty".into(),
                ));
            }
            if required_approvals == 0 || required_approvals > allowed_approvers.len() {
                return Err(ProtocolError::ValidationFailed(
                    "required_grant_approvals must be between 1 and grant_approvers length".into(),
                ));
            }

            if entry.action == "MULTISIG_CREDIT_GRANT" {
                let proofs = entry
                    .payload
                    .get("multisig_proofs")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "MULTISIG_CREDIT_GRANT requires payload.multisig_proofs array".into(),
                        )
                    })?;
                self.validate_multisig_credit_grant_proofs(
                    entry,
                    amount,
                    required_approvals,
                    &allowed_approvers,
                    proofs,
                )?;
            } else {
                let programmable = config
                    .get("programmable_multisig")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "PROGRAMMABLE_CREDIT_GRANT requires programmable_multisig policy settings"
                                .into(),
                        )
                    })?;
                if !programmable
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return Err(ProtocolError::ValidationFailed(
                        "PROGRAMMABLE_CREDIT_GRANT is disabled by governance policy".into(),
                    ));
                }

                let policy_id = programmable
                    .get("policy_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "programmable_multisig requires policy_id".into(),
                        )
                    })?;
                let payload_policy_id = entry
                    .payload
                    .get("policy_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "PROGRAMMABLE_CREDIT_GRANT requires payload.policy_id".into(),
                        )
                    })?;
                if payload_policy_id != policy_id {
                    return Err(ProtocolError::ValidationFailed(
                        "PROGRAMMABLE_CREDIT_GRANT payload.policy_id does not match governance policy"
                            .into(),
                    ));
                }

                let allowed_actors: HashSet<String> = programmable
                    .get("actors")
                    .and_then(Value::as_array)
                    .map(|actors| {
                        actors
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if allowed_actors.is_empty() {
                    return Err(ProtocolError::ValidationFailed(
                        "programmable_multisig requires at least one automation actor".into(),
                    ));
                }
                if !allowed_actors.contains(&entry.author) {
                    return Err(ProtocolError::ValidationFailed(
                        "PROGRAMMABLE_CREDIT_GRANT author is not an approved automation actor"
                            .into(),
                    ));
                }

                let max_grant_amount = programmable
                    .get("max_grant_amount")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::MAX);
                if amount > max_grant_amount {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "PROGRAMMABLE_CREDIT_GRANT amount exceeds policy max_grant_amount {max_grant_amount}"
                    )));
                }
            }
        }

        if entry.action == "SPONSOR_USAGE" {
            if entry.author != entry.object_id {
                return Err(ProtocolError::ValidationFailed(
                    "sponsored usage requires author to equal builder object_id".into(),
                ));
            }

            let credit_grant_id = entry
                .payload
                .get("credit_grant_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "sponsored usage requires payload.credit_grant_id".into(),
                    )
                })?;

            let sponsorship_id = entry
                .payload
                .get("sponsorship_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "sponsored usage requires payload.sponsorship_id".into(),
                    )
                })?;

            let entries = self.storage.namespace_entries(&entry.namespace)?;
            let grant_exists = entries.iter().any(|existing| {
                existing.entry_id.to_string() == credit_grant_id
                    && existing.object_id == entry.object_id
                    && (existing.action == "MULTISIG_CREDIT_GRANT"
                        || existing.action == "PROGRAMMABLE_CREDIT_GRANT")
            });
            if !grant_exists {
                return Err(ProtocolError::ValidationFailed(
                    "payload.credit_grant_id does not reference an active builder grant".into(),
                ));
            }

            if entries.iter().any(|existing| {
                existing
                    .payload
                    .get("sponsorship_id")
                    .and_then(Value::as_str)
                    == Some(sponsorship_id)
            }) {
                return Err(ProtocolError::ValidationFailed(
                    "sponsorship_id has already been used".into(),
                ));
            }

            let current_balance =
                self.compute_builder_credit_balance(&entry.namespace, &entry.object_id)?;
            if current_balance < amount as i128 {
                return Err(ProtocolError::ValidationFailed(format!(
                    "insufficient builder credits: available {current_balance}, requested {amount}"
                )));
            }

            if let Some(max_daily_spend) = config.get("max_daily_spend").and_then(Value::as_u64) {
                let day_start = entry.timestamp - (entry.timestamp.rem_euclid(86_400));
                let daily_spend: u64 = entries
                    .iter()
                    .filter(|existing| {
                        existing.object_id == entry.object_id
                            && existing.action == "SPONSOR_USAGE"
                            && existing.timestamp >= day_start
                            && existing.timestamp <= entry.timestamp
                    })
                    .filter_map(|existing| existing.payload.get("amount").and_then(Value::as_u64))
                    .sum();
                if daily_spend.saturating_add(amount) > max_daily_spend {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "daily sponsored spend limit exceeded: cap {max_daily_spend}, attempted {}",
                        daily_spend.saturating_add(amount)
                    )));
                }
            }
        }

        Ok(())
    }

    fn envelope_multisig_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let targeted_actions = config
            .get("actions")
            .and_then(Value::as_array)
            .map(|actions| {
                actions
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<HashSet<&str>>()
            });
        if let Some(actions) = targeted_actions {
            if !actions.is_empty() && !actions.contains(entry.action.as_str()) {
                return Ok(());
            }
        }

        let allowed_signers = config
            .get("allowed_signers")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "envelope_multisig_policy requires allowed_signers array".into(),
                )
            })?;
        let mut allowed_signer_set: HashSet<&str> = HashSet::new();
        for signer in allowed_signers {
            let signer = signer.as_str().ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "envelope_multisig_policy allowed_signers entries must be strings".into(),
                )
            })?;
            if !allowed_signer_set.insert(signer) {
                return Err(ProtocolError::ValidationFailed(
                    "envelope_multisig_policy allowed_signers entries must be unique".into(),
                ));
            }
        }
        if allowed_signer_set.is_empty() {
            return Err(ProtocolError::ValidationFailed(
                "envelope_multisig_policy allowed_signers cannot be empty".into(),
            ));
        }

        let threshold = config
            .get("threshold")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "envelope_multisig_policy requires threshold".into(),
                )
            })? as usize;
        if threshold == 0 || threshold > allowed_signer_set.len() {
            return Err(ProtocolError::ValidationFailed(
                "envelope_multisig_policy threshold must be between 1 and allowed_signers length"
                    .into(),
            ));
        }

        let expected_scope = config
            .get("signature_scope")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "envelope_multisig_policy requires signature_scope".into(),
                )
            })?;

        let envelope_multisig = entry
            .payload
            .get("envelope_multisig")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "payload.envelope_multisig is required when envelope_multisig_policy is enabled"
                        .into(),
                )
            })?;

        let received_scope = envelope_multisig
            .get("signature_scope")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "payload.envelope_multisig.signature_scope is required".into(),
                )
            })?;
        if received_scope != expected_scope {
            return Err(ProtocolError::ValidationFailed(
                "payload.envelope_multisig.signature_scope does not match namespace policy".into(),
            ));
        }

        let signer_records = envelope_multisig
            .get("signers")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "payload.envelope_multisig.signers must be an array".into(),
                )
            })?;
        let mut unique_signers: HashSet<String> = HashSet::new();
        let mut signer_roles: HashMap<String, String> = HashMap::new();
        for signer_record in signer_records {
            let (signer_id, signer_role) = if let Some(signer_id) = signer_record.as_str() {
                (signer_id, None)
            } else {
                let signer_obj = signer_record.as_object().ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "payload.envelope_multisig.signers entries must be strings or objects"
                            .into(),
                    )
                })?;
                let signer_id = signer_obj
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "payload.envelope_multisig.signers object entries require id".into(),
                        )
                    })?;
                let signer_role = signer_obj.get("role").and_then(Value::as_str);
                (signer_id, signer_role)
            };

            if !allowed_signer_set.contains(signer_id) {
                return Err(ProtocolError::ValidationFailed(
                    "payload.envelope_multisig.signers includes signer outside allowed_signers"
                        .into(),
                ));
            }
            unique_signers.insert(signer_id.to_string());
            if let Some(role) = signer_role {
                signer_roles.insert(signer_id.to_string(), role.to_string());
            }
        }

        if unique_signers.len() < threshold {
            return Err(ProtocolError::ValidationFailed(format!(
                "payload.envelope_multisig.signers must include at least {threshold} unique signers"
            )));
        }

        if let Some(required_roles) = config.get("required_roles").and_then(Value::as_array) {
            let mut present_roles: HashSet<&str> = HashSet::new();
            for role in signer_roles.values() {
                present_roles.insert(role.as_str());
            }
            for required_role in required_roles {
                let required_role = required_role.as_str().ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "envelope_multisig_policy required_roles entries must be strings".into(),
                    )
                })?;
                if !present_roles.contains(required_role) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "payload.envelope_multisig.signers is missing required role {required_role}"
                    )));
                }
            }
        }

        Ok(())
    }

    fn privacy_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let allow_encryption = config
            .get("allow_encryption")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if entry.privacy_mode != PrivacyMode::None && !allow_encryption {
            return Err(ProtocolError::ValidationFailed(format!(
                "namespace {} does not permit encrypted payloads",
                entry.namespace
            )));
        }
        if entry.privacy_mode == PrivacyMode::None {
            return Ok(());
        }
        if entry.ciphertext_hex.is_none()
            || entry.nonce_hex.is_none()
            || entry.payload_commitment.is_none()
        {
            return Err(ProtocolError::ValidationFailed(
                "encrypted entries must include ciphertext, nonce, and payload_commitment".into(),
            ));
        }
        if entry.privacy_mode == PrivacyMode::Passphrase
            && (entry.salt_hex.is_none() || entry.kdf_params.is_none())
        {
            return Err(ProtocolError::ValidationFailed(
                "passphrase mode requires salt_hex and kdf_params".into(),
            ));
        }
        if entry.privacy_mode == PrivacyMode::Hybrid {
            if entry.key_wrapped_secrets.is_empty() {
                return Err(ProtocolError::ValidationFailed(
                    "hybrid mode requires key_wrapped_secrets".into(),
                ));
            }
            for reader_id in &entry.authorized_readers {
                if !entry
                    .key_wrapped_secrets
                    .iter()
                    .any(|wrapped| &wrapped.reader_id == reader_id)
                {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "hybrid mode missing key wrap for authorized reader `{reader_id}`"
                    )));
                }
            }
            if let Some(policy_id) = entry.custodian_policy_id.as_deref() {
                if !self.is_governance_approved_custodian_policy(policy_id) {
                    return Err(ProtocolError::ValidationFailed(
                        "custodian policy is not governance-approved".into(),
                    ));
                }
            }
            for (field, readers) in &entry.field_reader_acls {
                if readers.is_empty() {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "field_reader_acls[{field}] must include at least one reader"
                    )));
                }
                if !readers.iter().all(|reader| {
                    entry
                        .authorized_readers
                        .iter()
                        .any(|allowed| allowed == reader)
                }) {
                    return Err(ProtocolError::ValidationFailed(
                        "field_reader_acls readers must be present in authorized_readers".into(),
                    ));
                }
            }
        }
        let receipt = entry.consent_receipt.as_ref().ok_or_else(|| {
            ProtocolError::ValidationFailed(
                "encrypted entries require an embedded consent_receipt".into(),
            )
        })?;
        if Some(&receipt.data_hash) != entry.payload_commitment.as_ref() {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt data_hash must match payload commitment".into(),
            ));
        }
        if receipt.expires_at <= receipt.granted_at {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt must expire after grant timestamp".into(),
            ));
        }
        if receipt.authorized_readers != entry.authorized_readers {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt authorized_readers must match entry".into(),
            ));
        }
        if receipt.custodian_policy_id != entry.custodian_policy_id {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt custodian_policy_id must match entry".into(),
            ));
        }
        if receipt.field_reader_acls != entry.field_reader_acls {
            return Err(ProtocolError::ValidationFailed(
                "consent receipt field_reader_acls must match entry".into(),
            ));
        }

        if entry.payload.get("privacy_mode").and_then(Value::as_str) == Some("field_selective_v1") {
            self.validate_selective_privacy_payload(entry)?;
        }
        Ok(())
    }

    fn is_governance_approved_custodian_policy(&self, _policy_id: &str) -> bool {
        true
    }

    fn validate_selective_privacy_payload(&self, entry: &LedgerEntry) -> Result<()> {
        let public_fields = entry
            .payload
            .get("public_fields")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "field_selective_v1 requires payload.public_fields object".into(),
                )
            })?;
        let allowlist = entry
            .payload
            .get("public_allowlist")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "field_selective_v1 requires payload.public_allowlist string array".into(),
                )
            })?;
        let mut allowlisted_fields = allowlist
            .iter()
            .map(|field| {
                field.as_str().map(str::to_owned).ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "payload.public_allowlist values must be strings".into(),
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        allowlisted_fields.sort();
        allowlisted_fields.dedup();

        if allowlisted_fields.len() != public_fields.len()
            || !allowlisted_fields
                .iter()
                .all(|field| public_fields.contains_key(field))
        {
            return Err(ProtocolError::ValidationFailed(
                "payload.public_allowlist must exactly match payload.public_fields keys".into(),
            ));
        }

        let expected_public_fields_commitment = {
            let canonical = canonical_json(&Value::Object(public_fields.clone()));
            hex::encode(Sha256::digest(canonical.as_bytes()))
        };
        let public_fields_commitment = entry
            .payload
            .get("public_fields_commitment")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "field_selective_v1 requires payload.public_fields_commitment".into(),
                )
            })?;
        if public_fields_commitment != expected_public_fields_commitment {
            return Err(ProtocolError::ValidationFailed(
                "payload.public_fields_commitment does not match canonical public_fields".into(),
            ));
        }

        if entry
            .payload
            .get("encrypted_fields_commitment")
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(ProtocolError::ValidationFailed(
                "field_selective_v1 requires payload.encrypted_fields_commitment".into(),
            ));
        }

        Ok(())
    }

    fn validate_multisig_credit_grant_proofs(
        &self,
        entry: &LedgerEntry,
        amount: u64,
        required_approvals: usize,
        allowed_approvers: &HashMap<String, String>,
        proofs: &[Value],
    ) -> Result<()> {
        let mut unique_approvals: HashSet<String> = HashSet::new();
        for proof in proofs {
            let approver = proof
                .get("approver")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "MULTISIG_CREDIT_GRANT proof requires approver".into(),
                    )
                })?;
            let configured_public_key = allowed_approvers.get(approver).ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "MULTISIG_CREDIT_GRANT includes approver outside grant_approvers".into(),
                )
            })?;

            let verifying_key_hex =
                proof
                    .get("public_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "MULTISIG_CREDIT_GRANT proof requires public_key".into(),
                        )
                    })?;
            if verifying_key_hex != configured_public_key {
                return Err(ProtocolError::ValidationFailed(format!(
                    "MULTISIG_CREDIT_GRANT public_key does not match configured key for approver {approver}"
                )));
            }
            let verifying_key = parse_verifying_key(verifying_key_hex).map_err(|err| {
                ProtocolError::ValidationFailed(format!(
                    "invalid MULTISIG_CREDIT_GRANT public_key for approver {approver}: {err}"
                ))
            })?;

            let signature_hex =
                proof
                    .get("signature")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "MULTISIG_CREDIT_GRANT proof requires signature".into(),
                        )
                    })?;
            let signature_bytes = hex::decode(signature_hex).map_err(|err| {
                ProtocolError::ValidationFailed(format!(
                    "invalid MULTISIG_CREDIT_GRANT signature hex for approver {approver}: {err}"
                ))
            })?;
            let signature = Signature::from_slice(&signature_bytes).map_err(|err| {
                ProtocolError::ValidationFailed(format!(
                    "invalid MULTISIG_CREDIT_GRANT signature bytes for approver {approver}: {err}"
                ))
            })?;

            let message = self.multisig_credit_grant_signing_message(entry, amount, approver)?;
            if !verify_signature(&verifying_key, message.as_bytes(), &signature) {
                return Err(ProtocolError::ValidationFailed(format!(
                    "MULTISIG_CREDIT_GRANT signature verification failed for approver {approver}"
                )));
            }

            unique_approvals.insert(approver.to_string());
        }

        if unique_approvals.len() < required_approvals {
            return Err(ProtocolError::ValidationFailed(format!(
                "MULTISIG_CREDIT_GRANT requires at least {required_approvals} unique approvals"
            )));
        }

        Ok(())
    }

    fn multisig_credit_grant_signing_message(
        &self,
        entry: &LedgerEntry,
        amount: u64,
        approver: &str,
    ) -> Result<String> {
        serde_json::to_string(&serde_json::json!({
            "entry_id": entry.entry_id,
            "namespace": entry.namespace,
            "action": entry.action,
            "object_id": entry.object_id,
            "author": entry.author,
            "amount": amount,
            "timestamp": entry.timestamp,
            "approver": approver
        }))
        .map_err(|err| {
            ProtocolError::ValidationFailed(format!(
                "failed to serialize MULTISIG_CREDIT_GRANT signing payload: {err}"
            ))
        })
    }

    fn compute_builder_credit_balance(&self, namespace: &str, builder_id: &str) -> Result<i128> {
        let entries = self.storage.namespace_entries(&namespace.to_string())?;
        let mut seen_sponsorship_ids: HashSet<String> = HashSet::new();
        let mut balance: i128 = 0;

        for entry in entries {
            if entry.object_id != builder_id {
                continue;
            }

            let amount = entry
                .payload
                .get("amount")
                .and_then(Value::as_u64)
                .unwrap_or_default() as i128;
            match entry.action.as_str() {
                "CREDIT_GRANT" | "MULTISIG_CREDIT_GRANT" | "PROGRAMMABLE_CREDIT_GRANT" => {
                    balance += amount
                }
                "SPONSOR_USAGE" => {
                    let sponsorship_id = entry
                        .payload
                        .get("sponsorship_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if !sponsorship_id.is_empty() && seen_sponsorship_ids.insert(sponsorship_id) {
                        balance -= amount;
                    }
                }
                _ => {}
            }
        }
        Ok(balance)
    }

    fn asset_control_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let issuer = entry
            .payload
            .get("issuer")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "asset control entries require payload.issuer".to_string(),
                )
            })?;
        let asset_code = entry
            .payload
            .get("asset_code")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "asset control entries require payload.asset_code".to_string(),
                )
            })?;

        let allowed_flags: HashSet<String> = config
            .get("allowed_policy_flags")
            .and_then(Value::as_array)
            .map(|flags| {
                flags
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();

        let disclosure_mode = entry
            .payload
            .get("disclosure")
            .and_then(Value::as_object)
            .and_then(|value| value.get("mode"))
            .and_then(Value::as_str)
            .unwrap_or("public");
        if !["public", "hashed"].contains(&disclosure_mode) {
            return Err(ProtocolError::ValidationFailed(format!(
                "unsupported disclosure mode '{disclosure_mode}'"
            )));
        }
        if disclosure_mode == "hashed"
            && entry
                .payload
                .get("disclosure")
                .and_then(Value::as_object)
                .and_then(|value| value.get("commitment"))
                .and_then(Value::as_str)
                .is_none()
        {
            return Err(ProtocolError::ValidationFailed(
                "hashed disclosure mode requires payload.disclosure.commitment".to_string(),
            ));
        }

        let payload_flags: Vec<String> = entry
            .payload
            .get("policy_flags")
            .and_then(Value::as_array)
            .map(|flags| {
                flags
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !allowed_flags.is_empty()
            && payload_flags
                .iter()
                .any(|flag| !allowed_flags.contains(flag))
        {
            return Err(ProtocolError::ValidationFailed(
                "asset policy flag is not allowed by governance".to_string(),
            ));
        }

        match entry.action.as_str() {
            "TRUSTLINE_OPEN" => {
                if entry.author != entry.object_id {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline opening requires author to equal account object_id".into(),
                    ));
                }
                let max_holding = entry
                    .payload
                    .get("max_holding")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "trustline opening requires payload.max_holding".into(),
                        )
                    })?;
                if max_holding == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline max_holding must be greater than zero".into(),
                    ));
                }
                Ok(())
            }
            "TRUSTLINE_CLOSE" => {
                if entry.author != entry.object_id {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline closing requires author to equal account object_id".into(),
                    ));
                }
                let current = self.compute_asset_holding(
                    &entry.namespace,
                    &entry.object_id,
                    issuer,
                    asset_code,
                )?;
                if current > 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline cannot close while holdings remain".into(),
                    ));
                }
                Ok(())
            }
            "ASSET_HOLD" => {
                let amount = entry
                    .payload
                    .get("amount")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "asset holds require numeric payload.amount".to_string(),
                        )
                    })?;
                if amount == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "asset hold amount must be greater than zero".into(),
                    ));
                }
                if entry.author != issuer {
                    return Err(ProtocolError::ValidationFailed(
                        "asset holds must be authorized by payload.issuer".into(),
                    ));
                }
                let trustline = self
                    .latest_asset_trustline(&entry.namespace, &entry.object_id, issuer, asset_code)?
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "no active trustline for requested issuer/asset".into(),
                        )
                    })?;
                if trustline.action == "TRUSTLINE_CLOSE" {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline is closed for requested issuer/asset".into(),
                    ));
                }
                let max_holding = trustline
                    .payload
                    .get("max_holding")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "active trustline missing max_holding".into(),
                        )
                    })?;
                let current = self.compute_asset_holding(
                    &entry.namespace,
                    &entry.object_id,
                    issuer,
                    asset_code,
                )?;
                if current.saturating_add(amount as i128) > max_holding as i128 {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "trustline capacity exceeded: cap {max_holding}, attempted {}",
                        current.saturating_add(amount as i128)
                    )));
                }
                Ok(())
            }
            "ASSET_REVOKE" => {
                let amount = entry
                    .payload
                    .get("amount")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "asset revocations require numeric payload.amount".to_string(),
                        )
                    })?;
                if amount == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "asset revocation amount must be greater than zero".into(),
                    ));
                }
                if entry.author != issuer {
                    return Err(ProtocolError::ValidationFailed(
                        "asset revocations must be authorized by payload.issuer".into(),
                    ));
                }
                let trustline = self
                    .latest_asset_trustline(&entry.namespace, &entry.object_id, issuer, asset_code)?
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "no active trustline for requested issuer/asset".into(),
                        )
                    })?;
                if trustline.action == "TRUSTLINE_CLOSE" {
                    return Err(ProtocolError::ValidationFailed(
                        "trustline is closed for requested issuer/asset".into(),
                    ));
                }
                let trustline_flags: HashSet<String> = trustline
                    .payload
                    .get("policy_flags")
                    .and_then(Value::as_array)
                    .map(|flags| {
                        flags
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if !trustline_flags.contains("clawback_enabled") {
                    return Err(ProtocolError::ValidationFailed(
                        "asset revocations require trustline policy flag clawback_enabled".into(),
                    ));
                }
                let current = self.compute_asset_holding(
                    &entry.namespace,
                    &entry.object_id,
                    issuer,
                    asset_code,
                )?;
                if current < amount as i128 {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "insufficient held assets for revocation: available {current}, requested {amount}"
                    )));
                }
                Ok(())
            }
            "ASSET_RELEASE" => {
                let amount = entry
                    .payload
                    .get("amount")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "asset releases require numeric payload.amount".to_string(),
                        )
                    })?;
                if amount == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "asset release amount must be greater than zero".into(),
                    ));
                }
                if entry.author != entry.object_id {
                    return Err(ProtocolError::ValidationFailed(
                        "asset releases must be signed by account holder".into(),
                    ));
                }
                let current = self.compute_asset_holding(
                    &entry.namespace,
                    &entry.object_id,
                    issuer,
                    asset_code,
                )?;
                if current < amount as i128 {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "insufficient held assets: available {current}, requested {amount}"
                    )));
                }
                Ok(())
            }
            "TRANSFER" => {
                let amount = entry
                    .payload
                    .get("amount")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "transfers require numeric payload.amount".to_string(),
                        )
                    })?;
                if amount == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "transfer amount must be greater than zero".into(),
                    ));
                }
                let recipient = entry
                    .payload
                    .get("to")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "transfers require payload.to (recipient DID)".to_string(),
                        )
                    })?;
                if recipient == entry.object_id {
                    return Err(ProtocolError::ValidationFailed(
                        "cannot transfer to self".into(),
                    ));
                }
                if recipient == entry.author {
                    return Err(ProtocolError::ValidationFailed(
                        "cannot transfer to self".into(),
                    ));
                }
                let sender_balance = self.compute_asset_holding(
                    &entry.namespace,
                    &entry.object_id,
                    issuer,
                    asset_code,
                )?;
                if sender_balance < amount as i128 {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "insufficient balance for transfer: available {sender_balance}, requested {amount}"
                    )));
                }
                let recipient_trustline = self.latest_asset_trustline(
                    &entry.namespace,
                    recipient,
                    issuer,
                    asset_code,
                )?;
                match recipient_trustline {
                    Some(ref tl) if tl.action == "TRUSTLINE_CLOSE" => {
                        return Err(ProtocolError::ValidationFailed(
                            "recipient trustline is closed".into(),
                        ));
                    }
                    Some(ref tl) => {
                        let max_holding = tl
                            .payload
                            .get("max_holding")
                            .and_then(Value::as_u64)
                            .ok_or_else(|| {
                                ProtocolError::ValidationFailed(
                                    "recipient trustline missing max_holding".into(),
                                )
                            })?;
                        let recipient_current = self.compute_asset_holding(
                            &entry.namespace,
                            recipient,
                            issuer,
                            asset_code,
                        )?;
                        if recipient_current.saturating_add(amount as i128) > max_holding as i128 {
                            return Err(ProtocolError::ValidationFailed(format!(
                                "recipient trustline capacity exceeded: cap {max_holding}, would be {}",
                                recipient_current.saturating_add(amount as i128)
                            )));
                        }
                    }
                    None => {
                        let require_trustline = config
                            .get("require_recipient_trustline")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        if require_trustline {
                            return Err(ProtocolError::ValidationFailed(
                                "recipient has no trustline for this asset".into(),
                            ));
                        }
                    }
                }
                Ok(())
            }
            _ => Err(ProtocolError::ValidationFailed(
                "asset control action is not supported".into(),
            )),
        }
    }

    fn latest_asset_trustline(
        &self,
        namespace: &str,
        account_id: &str,
        issuer: &str,
        asset_code: &str,
    ) -> Result<Option<LedgerEntry>> {
        let entries = self.storage.namespace_entries(&namespace.to_string())?;
        Ok(entries
            .into_iter()
            .filter(|entry| {
                entry.object_id == account_id
                    && matches!(entry.action.as_str(), "TRUSTLINE_OPEN" | "TRUSTLINE_CLOSE")
                    && entry.payload.get("issuer").and_then(Value::as_str) == Some(issuer)
                    && entry.payload.get("asset_code").and_then(Value::as_str) == Some(asset_code)
            })
            .max_by_key(|entry| entry.timestamp))
    }

    fn compute_asset_holding(
        &self,
        namespace: &str,
        account_id: &str,
        issuer: &str,
        asset_code: &str,
    ) -> Result<i128> {
        let entries = self.storage.namespace_entries(&namespace.to_string())?;
        let mut holding = 0_i128;
        for entry in entries {
            let amount = entry
                .payload
                .get("amount")
                .and_then(Value::as_u64)
                .unwrap_or_default() as i128;
            let entry_issuer = entry.payload.get("issuer").and_then(Value::as_str);
            let entry_asset = entry.payload.get("asset_code").and_then(Value::as_str);
            if entry_issuer != Some(issuer) || entry_asset != Some(asset_code) {
                continue;
            }

            if entry.object_id == account_id {
                match entry.action.as_str() {
                    "ASSET_HOLD" => holding = holding.saturating_add(amount),
                    "ASSET_RELEASE" => holding = holding.saturating_sub(amount),
                    "ASSET_REVOKE" => holding = holding.saturating_sub(amount),
                    "TRANSFER" => holding = holding.saturating_sub(amount),
                    _ => {}
                }
            } else if entry.action == "TRANSFER" {
                if let Some(recipient) = entry.payload.get("to").and_then(Value::as_str) {
                    if recipient == account_id {
                        holding = holding.saturating_add(amount);
                    }
                }
            }
        }
        Ok(holding)
    }

    fn extract_field<'a>(&self, entry: &'a LedgerEntry, field_path: &str) -> Result<&'a str> {
        match field_path {
            "object_id" => Ok(entry.object_id.as_str()),
            "action" => Ok(entry.action.as_str()),
            "author" => Ok(entry.author.as_str()),
            payload_field if payload_field.starts_with("payload.") => {
                let key = payload_field.trim_start_matches("payload.");
                entry
                    .payload
                    .get(key)
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(format!(
                            "payload field '{key}' must exist and be a string"
                        ))
                    })
            }
            other => Err(ProtocolError::ValidationFailed(format!(
                "unsupported field_path '{other}'"
            ))),
        }
    }

    fn rate_limit_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let max_writes = config
            .get("max_writes_per_window")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "rate_limit_policy requires { max_writes_per_window: N }".into(),
                )
            })? as usize;
        let window_secs = config
            .get("window_secs")
            .and_then(Value::as_u64)
            .unwrap_or(60) as i64;
        let now = chrono::Utc::now().timestamp();
        let cutoff = now - window_secs;
        let entries = self.storage.namespace_entries(&entry.namespace)?;
        let recent_count = entries
            .iter()
            .filter(|e| e.author == entry.author && e.timestamp >= cutoff)
            .count();
        if recent_count >= max_writes {
            return Err(ProtocolError::ValidationFailed(format!(
                "rate_limit_policy: author {} has submitted {} entries to namespace {} in the last {}s (limit: {})",
                entry.author, recent_count, entry.namespace, window_secs, max_writes
            )));
        }

        let wash_window_secs = config
            .get("wash_trade_window_secs")
            .and_then(Value::as_u64)
            .unwrap_or(0) as i64;
        let max_wash_cycles = config
            .get("max_wash_trade_cycles")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if wash_window_secs > 0 && max_wash_cycles > 0 && entry.action == "TRANSFER" {
            let recipient = entry.payload.get("to").and_then(Value::as_str).unwrap_or("");
            if !recipient.is_empty() {
                let wash_cutoff = now - wash_window_secs;
                let wash_count = entries
                    .iter()
                    .filter(|e| {
                        e.action == "TRANSFER"
                            && e.timestamp >= wash_cutoff
                            && ((e.author == entry.author
                                && e.payload.get("to").and_then(Value::as_str) == Some(recipient))
                                || (e.author == recipient
                                    && e.payload.get("to").and_then(Value::as_str)
                                        == Some(entry.author.as_str())))
                    })
                    .count();
                if wash_count >= max_wash_cycles {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "rate_limit_policy: wash-trade pattern detected between {} and {} ({} transfers in {}s, limit: {})",
                        entry.author, recipient, wash_count, wash_window_secs, max_wash_cycles
                    )));
                }
            }
        }

        Ok(())
    }


    fn checkpoint_anchor_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let fail = |message: String| ProtocolError::ValidationFailed(format!(
            "checkpoint_anchor_policy: {message}"
        ));
        if entry.action != "ANCHOR_CHECKPOINT" {
            return Err(fail(format!(
                "unsupported action '{}'; only ANCHOR_CHECKPOINT is accepted",
                entry.action
            )));
        }
        let height = entry
            .payload
            .get("height")
            .and_then(Value::as_u64)
            .ok_or_else(|| fail("payload.height is required".to_string()))?;
        let block_hash = entry
            .payload
            .get("block_hash")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("payload.block_hash is required".to_string()))?;
        let anchor_public_key = entry
            .payload
            .get("anchor_public_key")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("payload.anchor_public_key is required".to_string()))?;
        let anchor_signature = entry
            .payload
            .get("anchor_signature")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("payload.anchor_signature is required".to_string()))?;

        let allowed_keys: HashSet<&str> = config
            .get("allowed_anchor_keys")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if allowed_keys.is_empty() {
            return Err(fail(
                "config requires at least one allowed_anchor_keys entry".to_string(),
            ));
        }
        if !allowed_keys
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(anchor_public_key))
        {
            return Err(fail(format!(
                "anchor key {anchor_public_key} is not in allowed_anchor_keys"
            )));
        }

        let latest_height = self
            .storage
            .latest_height()
            .map_err(|err| fail(format!("storage error: {err}")))?;
        if height > latest_height {
            return Err(fail(format!(
                "cannot anchor height {height}; chain tip is {latest_height}"
            )));
        }
        let block = self
            .storage
            .get_block(height)
            .map_err(|err| fail(format!("storage error: {err}")))?
            .ok_or_else(|| fail(format!("no stored block at height {height}")))?;
        let actual_hash = hash_block_header(&block.header);
        if !actual_hash.eq_ignore_ascii_case(block_hash) {
            return Err(fail(format!(
                "block hash mismatch at height {height}: expected {actual_hash}"
            )));
        }

        let verifying_key = SlhDsaVerifyingKey::from_public_key_hex(anchor_public_key)
            .map_err(|err| fail(format!("invalid anchor public key: {err}")))?;
        verify_slhdsa(
            &verifying_key,
            SLH_DSA_SIGNING_DOMAIN,
            checkpoint_anchor_message(height, block_hash).as_bytes(),
            anchor_signature,
        )
        .map_err(|err| fail(format!("invalid anchor signature: {err}")))?;

        let namespace_entries = self
            .storage
            .namespace_entries(&entry.namespace)
            .map_err(|err| fail(format!("storage error: {err}")))?;
        // Re-validating an anchor that is already stored (gossip receipt, block
        // replay, restart) must not trip the monotonic rule, so compare against
        // anchors other than this very entry.
        if let Some(previous) = namespace_entries
            .iter()
            .filter(|prior| prior.action == "ANCHOR_CHECKPOINT")
            .filter(|prior| prior.entry_id != entry.entry_id)
            .filter_map(|prior| prior.payload.get("height").and_then(Value::as_u64))
            .max()
        {
            if height <= previous {
                return Err(fail(format!(
                    "anchor height {height} must be greater than the last anchor {previous}"
                )));
            }
        }

        Ok(())
    }

    fn wasm_runtime_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let module_id = entry
            .payload
            .get("module_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "wasm runtime entries require payload.module_id".to_string(),
                )
            })?;
        if module_id != entry.object_id {
            return Err(ProtocolError::ValidationFailed(
                "wasm runtime object_id must equal payload.module_id".to_string(),
            ));
        }

        let allowed_classes: HashSet<String> = config
            .get("allowed_module_classes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        match entry.action.as_str() {
            "REGISTER_MODULE" => {
                let module_class = entry
                    .payload
                    .get("module_class")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "register module requires payload.module_class".to_string(),
                        )
                    })?;
                if !allowed_classes.is_empty() && !allowed_classes.contains(module_class) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "module_class '{module_class}' is not governance approved"
                    )));
                }
                if entry
                    .payload
                    .get("wasm_hash")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "register module requires payload.wasm_hash".to_string(),
                    ));
                }
                if entry
                    .payload
                    .get("audit_hash")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "register module requires payload.audit_hash".to_string(),
                    ));
                }
                if entry
                    .payload
                    .get("wasm_bytes")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "register module requires payload.wasm_bytes (base64-encoded WASM bytecode)".to_string(),
                    ));
                }

                // ── Ownership enforcement ──────────────────────────────
                // If this module_id was previously registered, only the
                // original deployer (author) may submit a new registration
                // (upgrade).  Any other wallet is rejected.
                let existing_entries = self
                    .storage
                    .namespace_entries(&"execution.module".to_string())
                    .map_err(|e| {
                        ProtocolError::ValidationFailed(format!(
                            "storage error during ownership check: {e}"
                        ))
                    })?;
                for prior in existing_entries.iter() {
                    if prior.object_id == *module_id
                        && prior.action == "REGISTER_MODULE"
                        && prior.author != entry.author
                    {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "module '{}' is owned by '{}'; only the original deployer can update it",
                            module_id, prior.author
                        )));
                    }
                }

                Ok(())
            }
            "ACTIVATE_MODULE" => {
                let required_approvals = config
                    .get("required_governance_approvals")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                let approvals = entry
                    .payload
                    .get("governance_approvals")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "activate module requires payload.governance_approvals".to_string(),
                        )
                    })?;
                if approvals < required_approvals {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "governance approvals {approvals} below required {required_approvals}"
                    )));
                }

                // ── Ownership enforcement ──────────────────────────────
                // Only the original deployer can activate or re-activate
                // their own module.
                let existing_entries = self
                    .storage
                    .namespace_entries(&"execution.module".to_string())
                    .map_err(|e| {
                        ProtocolError::ValidationFailed(format!(
                            "storage error during ownership check: {e}"
                        ))
                    })?;
                for prior in existing_entries.iter() {
                    if prior.object_id == *module_id
                        && prior.action == "REGISTER_MODULE"
                        && prior.author != entry.author
                    {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "module '{}' is owned by '{}'; only the original deployer can activate it",
                            module_id, prior.author
                        )));
                    }
                }

                Ok(())
            }
            "EXECUTE_MODULE" => {
                let gas_limit = entry
                    .payload
                    .get("deterministic_gas_limit")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "execute module requires payload.deterministic_gas_limit".to_string(),
                        )
                    })?;
                if gas_limit == 0 {
                    return Err(ProtocolError::ValidationFailed(
                        "deterministic gas limit must be greater than zero".to_string(),
                    ));
                }
                if entry
                    .payload
                    .get("deterministic_receipt_hash")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "execute module requires payload.deterministic_receipt_hash".to_string(),
                    ));
                }
                Ok(())
            }
            "STATE_WRITE" => {
                // Host-generated module state. The executing node ran the
                // WASM and sealed the write; peers verify the tamper-evident
                // commitment over (module_id, key, value) instead of
                // re-executing nondeterministic module code.
                let key = entry
                    .payload
                    .get("state_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "state write requires payload.state_key".to_string(),
                        )
                    })?;
                let value = entry
                    .payload
                    .get("state_value")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(
                            "state write requires payload.state_value".to_string(),
                        )
                    })?;
                let canonical =
                    format!("STATE_WRITE\n{module_id}\n{key}\n{value}");
                let expected = hex::encode(Sha256::digest(canonical.as_bytes()));
                if entry.signature != expected {
                    return Err(ProtocolError::ValidationFailed(
                        "state write commitment mismatch".to_string(),
                    ));
                }
                Ok(())
            }
            _ => Err(ProtocolError::ValidationFailed(
                "wasm runtime action is not supported".to_string(),
            )),
        }
    }

    fn interop_adapter_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let allowed_standards: HashSet<String> = config
            .get("allowed_standards")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let standard = entry
            .payload
            .get("standard")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "interop adapter entries require payload.standard".to_string(),
                )
            })?;
        if !allowed_standards.is_empty() && !allowed_standards.contains(standard) {
            return Err(ProtocolError::ValidationFailed(format!(
                "interop standard '{standard}' is not governance approved"
            )));
        }

        match entry.action.as_str() {
            "REGISTER_ADAPTER" => {
                if entry
                    .payload
                    .get("adapter_id")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "register adapter requires payload.adapter_id".to_string(),
                    ));
                }
                if entry
                    .payload
                    .get("spec_ref")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "register adapter requires payload.spec_ref".to_string(),
                    ));
                }
                Ok(())
            }
            "LINK_IDENTIFIER" => {
                if entry
                    .payload
                    .get("remote_id")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "link identifier requires payload.remote_id".to_string(),
                    ));
                }
                Ok(())
            }
            "EMIT_PROOF" => {
                if entry
                    .payload
                    .get("proof_hash")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "emit proof requires payload.proof_hash".to_string(),
                    ));
                }
                Ok(())
            }
            _ => Err(ProtocolError::ValidationFailed(
                "interop adapter action is not supported".to_string(),
            )),
        }
    }

    fn load_module_state_value(&self, module_id: &str, key: &str) -> Option<String> {
        let entries = self
            .storage
            .namespace_entries(&"execution.module".to_string())
            .ok()?;
        entries
            .iter()
            .filter(|e| e.object_id == module_id && e.action == "STATE_WRITE")
            .filter(|e| {
                e.payload.get("state_key").and_then(|v| v.as_str()) == Some(key)
            })
            .max_by_key(|e| (e.timestamp, e.entry_id))
            .and_then(|e| {
                e.payload
                    .get("state_value")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            })
    }

    fn ctzn_citizenship_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let module_id = config
            .get("ctzn_module_id")
            .and_then(Value::as_str)
            .unwrap_or("ctzn-token.v1");

        let required_schema = config.get("required_schema").and_then(Value::as_str);
        let required_tier: u64 = config
            .get("required_tier")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let current_height: Option<u64> = config
            .get("current_block_height")
            .and_then(Value::as_u64);

        let held_key = format!("held:{}", entry.author);
        let held_value = self.load_module_state_value(module_id, &held_key).ok_or_else(|| {
            ProtocolError::ValidationFailed(format!(
                "ctzn_citizenship_policy: author {} holds no CTZN tokens in module {}",
                entry.author, module_id
            ))
        })?;

        let token_ids: Vec<&str> = held_value.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if token_ids.is_empty() {
            return Err(ProtocolError::ValidationFailed(format!(
                "ctzn_citizenship_policy: author {} holds no CTZN tokens",
                entry.author
            )));
        }

        for tid in &token_ids {
            if self.load_module_state_value(module_id, &format!("burned:{tid}")).as_deref() == Some("true") {
                continue;
            }
            if self.load_module_state_value(module_id, &format!("revoked:{tid}")).as_deref() == Some("true") {
                continue;
            }

            if let Some(req_schema) = required_schema {
                let token_schema = self.load_module_state_value(module_id, &format!("schema:{tid}"));
                if token_schema.as_deref() != Some(req_schema) {
                    continue;
                }
            }

            let token_tier: u64 = self
                .load_module_state_value(module_id, &format!("tier:{tid}"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if token_tier < required_tier {
                continue;
            }

            if let Some(height) = current_height {
                if let Some(expiry_str) = self.load_module_state_value(module_id, &format!("expiry:{tid}")) {
                    if let Ok(expiry) = expiry_str.parse::<u64>() {
                        if height >= expiry {
                            continue;
                        }
                    }
                }
            }

            return Ok(());
        }

        Err(ProtocolError::ValidationFailed(format!(
            "ctzn_citizenship_policy: author {} has no qualifying active CTZN token (required_schema={:?}, required_tier={})",
            entry.author, required_schema, required_tier
        )))
    }

    fn civic_voting_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let proposal_ns = config
            .get("proposal_namespace")
            .and_then(Value::as_str)
            .unwrap_or("civic.proposal");
        let proposal_id = entry
            .payload
            .get("proposal_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "civic_voting_policy: payload.proposal_id is required".into(),
                )
            })?;

        if entry.action != "CAST_BALLOT" {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: unsupported action '{}' (expected CAST_BALLOT)",
                entry.action
            )));
        }

        let choice = entry
            .payload
            .get("choice")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "civic_voting_policy: payload.choice is required".into(),
                )
            })?;
        let valid_choices: Vec<&str> = config
            .get("valid_choices")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_else(|| vec!["yes", "no", "abstain"]);
        if !valid_choices.contains(&choice) {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: choice '{}' not in valid choices {:?}",
                choice, valid_choices
            )));
        }

        let proposal_entries = self
            .storage
            .namespace_entries(&proposal_ns.to_string())
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;

        let proposal_exists = proposal_entries.iter().any(|e| {
            e.action == "OPEN_PROPOSAL"
                && e.object_id == proposal_id
        });
        if !proposal_exists {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: proposal '{}' is not open or does not exist in namespace '{}'",
                proposal_id, proposal_ns
            )));
        }

        let is_closed = proposal_entries.iter().any(|e| {
            e.action == "CLOSE_PROPOSAL" && e.object_id == proposal_id
        });
        if is_closed {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: proposal '{}' has been closed", proposal_id
            )));
        }

        let ballot_ns = entry.namespace.clone();
        let ballot_entries = self
            .storage
            .namespace_entries(&ballot_ns)
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;

        let already_voted = ballot_entries.iter().any(|e| {
            e.action == "CAST_BALLOT"
                && e.author == entry.author
                && e.payload
                    .get("proposal_id")
                    .and_then(Value::as_str)
                    == Some(proposal_id)
        });
        if already_voted {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: wallet {} has already cast a ballot for proposal '{}'",
                entry.author, proposal_id
            )));
        }

        // One vote per verified person, not per wallet. A voter who holds
        // several wallets shares one registrar-issued person reference, from a
        // KYC approval or an attested registration, so the second ballot fails
        // even from a different wallet.
        let kyc_ns = config
            .get("kyc_namespace")
            .and_then(Value::as_str)
            .unwrap_or("identity.kyc");
        let registry_ns = config
            .get("registry_namespace")
            .and_then(Value::as_str)
            .unwrap_or("civic.registry");
        let require_registration = config
            .get("require_registration")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let person_refs = self.verified_person_refs(kyc_ns, registry_ns)?;
        let voter_person_ref = person_refs.get(&entry.author);
        if voter_person_ref.is_none() && require_registration {
            return Err(ProtocolError::ValidationFailed(format!(
                "civic_voting_policy: wallet {} has no approved identity or attested registration; only verified voters may vote",
                entry.author
            )));
        }
        if let Some(person_ref) = voter_person_ref {
            let duplicate_person = ballot_entries.iter().any(|prior| {
                prior.action == "CAST_BALLOT"
                    && prior.payload.get("proposal_id").and_then(Value::as_str)
                        == Some(proposal_id)
                    && prior.author != entry.author
                    && person_refs.get(&prior.author) == Some(person_ref)
            });
            if duplicate_person {
                return Err(ProtocolError::ValidationFailed(format!(
                    "civic_voting_policy: this person has already voted on proposal '{}' from another wallet; one vote per verified person",
                    proposal_id
                )));
            }
        }

        Ok(())
    }

    /// Reconstruct on-chain election state by replaying amendment entries
    /// in insertion order. Returns (election_json, races_vec).
    pub fn reconstruct_election(
        &self,
        election_id: &str,
    ) -> Result<(Value, Vec<Value>)> {
        fn upsert_race(races: &mut Vec<Value>, race: Value) {
            match race.get("race_id").and_then(Value::as_str) {
                Some(race_id) => {
                    match races
                        .iter_mut()
                        .find(|existing| {
                            existing.get("race_id").and_then(Value::as_str) == Some(race_id)
                        })
                    {
                        Some(existing) => *existing = race,
                        None => races.push(race),
                    }
                }
                None => races.push(race),
            }
        }

        let ns = "civic.election".to_string();
        let entries = self.storage.namespace_entries(&ns)
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        let mut races: Vec<Value> = Vec::new();
        let mut election: Value = json!({});
        for entry in entries.iter().filter(|e| e.object_id == election_id) {
            match entry.action.as_str() {
                "OPEN_ELECTION" => {
                    // Elections opened with an inline race list carry their races
                    // in the OPEN_ELECTION payload, so seed the reconstruction
                    // from it before applying later ADD_RACE/UPDATE_RACE entries.
                    election = entry.payload.clone();
                    if let Some(initial_races) =
                        entry.payload.get("races").and_then(Value::as_array)
                    {
                        for race in initial_races {
                            upsert_race(&mut races, race.clone());
                        }
                    }
                }
                "ADD_RACE" => {
                    if let Some(race) = entry.payload.get("race") {
                        upsert_race(&mut races, race.clone());
                    }
                }
                "REMOVE_RACE" => {
                    if let Some(race_id) = entry.payload.get("race_id").and_then(Value::as_str) {
                        races.retain(|r| r.get("race_id").and_then(Value::as_str) != Some(race_id));
                    }
                }
                "ADD_CANDIDATE" => {
                    if let Some(race_id) = entry.payload.get("race_id").and_then(Value::as_str) {
                        if let Some(candidate) = entry.payload.get("candidate") {
                            for race in races.iter_mut() {
                                if race.get("race_id").and_then(Value::as_str) == Some(race_id) {
                                    let mut candidates = race.get("candidates")
                                        .and_then(Value::as_array)
                                        .map(|a| a.clone())
                                        .unwrap_or_default();
                                    candidates.push(candidate.clone());
                                    if let Some(obj) = race.as_object_mut() {
                                        obj.insert("candidates".to_string(), Value::Array(candidates));
                                    }
                                }
                            }
                        }
                    }
                }
                "REMOVE_CANDIDATE" => {
                    if let Some(race_id) = entry.payload.get("race_id").and_then(Value::as_str) {
                        if let Some(cand_id) = entry.payload.get("candidate_id").and_then(Value::as_str) {
                            for race in races.iter_mut() {
                                if race.get("race_id").and_then(Value::as_str) == Some(race_id) {
                                    let candidates = race.get("candidates")
                                        .and_then(Value::as_array)
                                        .map(|a| a.iter()
                                            .filter(|c| c.get("candidate_id").and_then(Value::as_str) != Some(cand_id))
                                            .cloned()
                                            .collect())
                                        .unwrap_or_default();
                                    if let Some(obj) = race.as_object_mut() {
                                        obj.insert("candidates".to_string(), Value::Array(candidates));
                                    }
                                }
                            }
                        }
                    }
                }
                "UPDATE_RACE" => {
                    if let Some(race_id) = entry.payload.get("race_id").and_then(Value::as_str) {
                        for race in races.iter_mut() {
                            if race.get("race_id").and_then(Value::as_str) == Some(race_id) {
                                if let Some(updates) = entry.payload.get("updates").and_then(Value::as_object) {
                                    if let Some(obj) = race.as_object_mut() {
                                        for (k, v) in updates.iter() {
                                            obj.insert(k.clone(), v.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok((election, races))
    }

    fn election_race_policy(&self, entry: &LedgerEntry, _config: &Value) -> Result<()> {
        match entry.action.as_str() {
            "OPEN_ELECTION" | "CLOSE_ELECTION" => return Ok(()),
            _ => {}
        }

        let election_id = entry.payload.get("election_id").and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::ValidationFailed(
                "election_race_policy: payload.election_id is required".into()
            ))?;
        let ns = "civic.election".to_string();
        let entries = self.storage.namespace_entries(&ns)
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        let election_exists = entries.iter().any(|e| {
            e.action == "OPEN_ELECTION" && e.object_id == election_id
        });
        if !election_exists {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_race_policy: election {} does not exist", election_id
            )));
        }
        let is_closed = entries.iter().any(|e| {
            e.action == "CLOSE_ELECTION" && e.object_id == election_id
        });
        if is_closed {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_race_policy: election {} is closed", election_id
            )));
        }
        match entry.action.as_str() {
            "ADD_RACE" | "REMOVE_RACE" | "ADD_CANDIDATE" | "REMOVE_CANDIDATE" | "UPDATE_RACE" => Ok(()),
            other => Err(ProtocolError::ValidationFailed(format!(
                "election_race_policy: unsupported action {}", other
            ))),
        }
    }
    /// Check if a DID is an active admin via the admin-registry WASM smart contract.
    /// Returns true if the contract confirms admin status. Fails-closed: returns false
    /// if the contract is not deployed, not activated, or execution fails.
    fn check_admin_in_contract(&self, did: &str) -> bool {
        let params = serde_json::json!({"operation": "check_admin", "did": did}).to_string();
        match self.execute_wasm_module("admin-registry", &params, 500_000) {
            Ok(result) if result.success => {
                result.return_value.as_ref().and_then(|bytes| {
                    serde_json::from_slice::<serde_json::Value>(bytes).ok()
                }).and_then(|v| {
                    let is_admin = v.get("is_admin").and_then(|x| x.as_bool()).unwrap_or(false);
                    let revoked = v.get("revoked").and_then(|x| x.as_bool()).unwrap_or(false);
                    Some(is_admin && !revoked)
                }).unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Builds the verified DID -> person reference map for the identity KYC
    /// namespace. The latest APPROVE_KYC wins unless a REVOKE_KYC follows it.
    /// The person reference is issued by the civic administrator and is what
    /// makes one person equal to one vote, independent of wallet count. Ballot
    /// policies need every voter's reference, so reading the namespace once
    /// keeps validation linear instead of one storage scan per ballot.
    fn approved_person_refs(
        &self,
        kyc_ns: &str,
    ) -> Result<std::collections::HashMap<String, String>> {
        let entries = self
            .storage
            .namespace_entries(&kyc_ns.to_string())
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        let mut ordered: Vec<&LedgerEntry> = entries.iter().collect();
        ordered.sort_by_key(|e| e.timestamp);
        let mut approvals: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        for current in ordered {
            match current.action.as_str() {
                "APPROVE_KYC" => {
                    let person_ref = current
                        .payload
                        .get("person_ref")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    approvals.insert(current.object_id.clone(), person_ref);
                }
                "REVOKE_KYC" => {
                    approvals.remove(&current.object_id);
                }
                _ => {}
            }
        }
        Ok(approvals
            .into_iter()
            .filter_map(|(did, person_ref)| person_ref.map(|person_ref| (did, person_ref)))
            .collect())
    }

    /// Person references the ledger can hold to one vote, from document KYC
    /// approvals and attested registry enrolments alike. A DID present in both
    /// keeps its KYC reference, which is the stricter of the two.
    fn verified_person_refs(
        &self,
        kyc_ns: &str,
        registry_ns: &str,
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut refs = self.approved_person_refs(kyc_ns)?;
        for (did, registration) in self.active_voter_registrations(registry_ns)? {
            if let Some(person_ref) = registration.person_ref {
                refs.entry(did).or_insert(person_ref);
            }
        }
        Ok(refs)
    }

    fn kyc_verification_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let admin_ns = config.get("admin_namespace")
            .and_then(Value::as_str)
            .unwrap_or("civic.admin")
            .to_string();
        match entry.action.as_str() {
            "SUBMIT_KYC" => {
                if entry.object_id != entry.author {
                    return Err(ProtocolError::ValidationFailed(
                        "kyc_verification_policy: SUBMIT_KYC object_id must match author (self-submission)".into()
                    ));
                }
                if entry.privacy_flag {
                    if entry.ciphertext_hex.as_ref().map_or(true, |s| s.is_empty())
                        || entry.nonce_hex.as_ref().map_or(true, |s| s.is_empty())
                        || entry.payload_commitment.as_ref().map_or(true, |s| s.is_empty())
                    {
                        return Err(ProtocolError::ValidationFailed(
                            "kyc_verification_policy: encrypted SUBMIT_KYC requires ciphertext_hex, nonce_hex, payload_commitment".into()
                        ));
                    }
                    if !entry.payload.get("full_name").is_none() || !entry.payload.get("address").is_none() {
                        return Err(ProtocolError::ValidationFailed(
                            "kyc_verification_policy: encrypted SUBMIT_KYC must not contain cleartext full_name or address".into()
                        ));
                    }
                } else {
                    let full_name = entry.payload.get("full_name").and_then(Value::as_str)
                        .ok_or_else(|| ProtocolError::ValidationFailed("kyc_verification_policy: payload.full_name is required".into()))?;
                    let address = entry.payload.get("address").and_then(Value::as_str)
                        .ok_or_else(|| ProtocolError::ValidationFailed("kyc_verification_policy: payload.address is required".into()))?;
                    if full_name.trim().is_empty() || address.trim().is_empty() {
                        return Err(ProtocolError::ValidationFailed("kyc_verification_policy: full_name and address must not be empty".into()));
                    }
                }
                let kyc_ns = entry.namespace.clone();
                let existing = self.storage.namespace_entries(&kyc_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                let already_submitted = existing.iter().any(|e| e.action == "SUBMIT_KYC" && e.object_id == entry.object_id);
                if already_submitted {
                    let last_revoke = existing.iter().rev().find(|e| e.action == "REVOKE_KYC" && e.object_id == entry.object_id);
                    if last_revoke.is_none() {
                        return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: KYC already submitted for '{}'", entry.object_id)));
                    }
                }
            }
            "APPROVE_KYC" | "REVOKE_KYC" => {
                // Try smart contract admin check first (admin-registry WASM module)
                if !self.check_admin_in_contract(&entry.author) {
                    // Fallback to native namespace admin check
                    let admin_entries = self.storage.namespace_entries(&admin_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                    let assigned: HashSet<&str> = admin_entries.iter().filter(|e| e.action == "ASSIGN_ADMIN").filter_map(|e| e.payload.get("admin_did").and_then(Value::as_str)).collect();
                    let revoked: HashSet<&str> = admin_entries.iter().filter(|e| e.action == "REVOKE_ADMIN").filter_map(|e| e.payload.get("admin_did").and_then(Value::as_str)).collect();
                    if !assigned.difference(&revoked).any(|d| *d == entry.author) {
                        return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: author '{}' is not an authorized admin", entry.author)));
                    }
                }
                let kyc_ns = entry.namespace.clone();
                let existing = self.storage.namespace_entries(&kyc_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                let last_submit_pos = existing.iter().rposition(|e| e.action == "SUBMIT_KYC" && e.object_id == entry.object_id);
                let last_revoke_pos = existing.iter().rposition(|e| e.action == "REVOKE_KYC" && e.object_id == entry.object_id);
                let has_pending = match (last_submit_pos, last_revoke_pos) { (Some(s), Some(r)) => s > r, (Some(_), None) => true, _ => false };
                if !has_pending { return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: no pending SUBMIT_KYC for '{}'", entry.object_id))); }
                if entry.action == "APPROVE_KYC" {
                    let last_approve_pos = existing.iter().rposition(|e| e.action == "APPROVE_KYC" && e.object_id == entry.object_id);
                    let already_approved = match (last_approve_pos, last_revoke_pos) {
                        (Some(a), Some(r)) => a > r,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    let person_ref = entry
                        .payload
                        .get("person_ref")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty());
                    if already_approved {
                        // Identities approved before person references existed can be
                        // backfilled in place: the registrar re-approves with a
                        // reference and the identity becomes linkable without a
                        // revoke/re-approve gap that would erase its voting rights.
                        let prior_ref = last_approve_pos
                            .and_then(|pos| existing.get(pos))
                            .and_then(|e| e.payload.get("person_ref"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty());
                        if prior_ref.is_some() || person_ref.is_none() {
                            return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: KYC already approved for '{}'", entry.object_id)));
                        }
                    }
                    // One verified person holds one identity, no matter how many
                    // wallets they create. The administrator issues a person
                    // reference (a hash of the verified identity document), and
                    // the ledger refuses a second approval with the same one.
                    let require_person_ref = config
                        .get("require_person_ref")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if person_ref.is_none() && require_person_ref {
                        return Err(ProtocolError::ValidationFailed(
                            "kyc_verification_policy: APPROVE_KYC requires payload.person_ref (a registrar-issued reference to the verified identity)".into()
                        ));
                    }
                    if let Some(person_ref) = person_ref {
                        let kyc_ns = entry.namespace.clone();
                        let kyc_entries = self.storage.namespace_entries(&kyc_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                        let duplicate = kyc_entries.iter().any(|other| {
                            other.action == "APPROVE_KYC"
                                && other.object_id != entry.object_id
                                && other.payload.get("person_ref").and_then(Value::as_str).map(str::trim) == Some(person_ref)
                        });
                        if duplicate {
                            return Err(ProtocolError::ValidationFailed(format!(
                                "kyc_verification_policy: person reference '{}' is already approved for another identity; one verified person holds one Citizen identity",
                                person_ref
                            )));
                        }
                    }
                }
                if entry.action == "REVOKE_KYC" {
                    let last_approve_pos = existing.iter().rposition(|e| e.action == "APPROVE_KYC" && e.object_id == entry.object_id);
                    if match (last_revoke_pos, last_approve_pos) { (Some(r), Some(a)) => r > a, (Some(_), None) => true, _ => false } {
                        return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: KYC already revoked for '{}'", entry.object_id)));
                    }
                }
            }
            other => return Err(ProtocolError::ValidationFailed(format!("kyc_verification_policy: unsupported action '{}'", other))),
        }
        Ok(())
    }
    fn admin_assignment_policy(&self, entry: &LedgerEntry, _config: &Value) -> Result<()> {
        match entry.action.as_str() {
            "ASSIGN_ADMIN" => {
                let admin_did = entry.payload.get("admin_did").and_then(Value::as_str).ok_or_else(|| ProtocolError::ValidationFailed("admin_assignment_policy: payload.admin_did is required".into()))?;
                if admin_did == entry.author {
                    let existing = self.storage.namespace_entries(&"civic.admin".to_string()).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                    if existing.iter().any(|e| e.action == "ASSIGN_ADMIN") {
                        return Err(ProtocolError::ValidationFailed("admin_assignment_policy: cannot assign admin role to self".into()));
                    }
                }
                let existing = self.storage.namespace_entries(&"civic.admin".to_string()).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                if existing.iter().any(|e| e.action == "ASSIGN_ADMIN" && e.payload.get("admin_did").and_then(Value::as_str) == Some(admin_did)) {
                    return Err(ProtocolError::ValidationFailed(format!("admin_assignment_policy: '{}' is already an admin", admin_did)));
                }
                Ok(())
            }
            "REVOKE_ADMIN" => {
                let admin_did = entry.payload.get("admin_did").and_then(Value::as_str).ok_or_else(|| ProtocolError::ValidationFailed("admin_assignment_policy: payload.admin_did is required".into()))?;
                let existing = self.storage.namespace_entries(&"civic.admin".to_string()).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
                if !existing.iter().any(|e| e.action == "ASSIGN_ADMIN" && e.payload.get("admin_did").and_then(Value::as_str) == Some(admin_did)) {
                    return Err(ProtocolError::ValidationFailed(format!("admin_assignment_policy: cannot revoke '{}': not an admin", admin_did)));
                }
                if existing.iter().any(|e| e.action == "REVOKE_ADMIN" && e.payload.get("admin_did").and_then(Value::as_str) == Some(admin_did)) {
                    return Err(ProtocolError::ValidationFailed(format!("admin_assignment_policy: '{}' already revoked", admin_did)));
                }
                Ok(())
            }
            "SET_KYC_PUBLIC_KEY" => {
                let pk = entry.payload.get("kyc_encryption_public_key").and_then(Value::as_str).ok_or_else(|| ProtocolError::ValidationFailed("admin_assignment_policy: payload.kyc_encryption_public_key is required".into()))?;
                if pk.trim().is_empty() { return Err(ProtocolError::ValidationFailed("admin_assignment_policy: kyc_encryption_public_key must not be empty".into())); }
                Ok(())
            }
            other => Err(ProtocolError::ValidationFailed(format!("admin_assignment_policy: unsupported action '{}'", other))),
        }
    }
    fn civic_admin_gate(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        // Try smart contract admin check first (admin-registry WASM module)
        if !self.check_admin_in_contract(&entry.author) {
            // Fallback to native namespace admin check
            let admin_ns = config.get("admin_namespace").and_then(Value::as_str).unwrap_or("civic.admin").to_string();
            let admin_entries = self.storage.namespace_entries(&admin_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
            let assigned: HashSet<&str> = admin_entries.iter().filter(|e| e.action == "ASSIGN_ADMIN").filter_map(|e| e.payload.get("admin_did").and_then(Value::as_str)).collect();
            let revoked: HashSet<&str> = admin_entries.iter().filter(|e| e.action == "REVOKE_ADMIN").filter_map(|e| e.payload.get("admin_did").and_then(Value::as_str)).collect();
            if !assigned.difference(&revoked).any(|d| *d == entry.author) {
                return Err(ProtocolError::ValidationFailed(format!("civic_admin_gate: author '{}' is not an authorized admin", entry.author)));
            }
            if let Some(scope) = entry.payload.get("election_id").or_else(|| entry.payload.get("jurisdiction")) {
                let admin_scope = admin_entries.iter().rev().find(|e| e.action == "ASSIGN_ADMIN" && e.payload.get("admin_did").and_then(Value::as_str) == Some(&entry.author));
                if let Some(a) = admin_scope { let _ = (a, scope); }
            }
        }
        Ok(())
    }
    /// Active voter enrolments from the civic registry. A registration stays
    /// active until a REVOKE_VOTER for the same DID follows it, and jurisdiction
    /// updates amend the record in place.
    fn active_voter_registrations(
        &self,
        registry_ns: &str,
    ) -> Result<std::collections::HashMap<String, VoterRegistration>> {
        let entries = self
            .storage
            .namespace_entries(&registry_ns.to_string())
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        let mut ordered: Vec<&LedgerEntry> = entries.iter().collect();
        ordered.sort_by_key(|e| e.timestamp);
        let mut active: std::collections::HashMap<String, VoterRegistration> =
            std::collections::HashMap::new();
        for current in ordered {
            let voter_did = current
                .payload
                .get("voter_did")
                .and_then(Value::as_str)
                .unwrap_or(current.object_id.as_str())
                .to_owned();
            match current.action.as_str() {
                "REGISTER_VOTER" | "UPDATE_JURISDICTION" => {
                    let mut registration = active.remove(&voter_did).unwrap_or_default();
                    let path = current
                        .payload
                        .get("new_jurisdiction_path")
                        .or_else(|| current.payload.get("jurisdiction_path"))
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect::<Vec<_>>()
                        });
                    if let Some(path) = path {
                        registration.jurisdiction = path;
                    }
                    if let Some(person_ref) = current
                        .payload
                        .get("person_ref")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                    {
                        registration.person_ref = Some(person_ref.to_owned());
                    }
                    active.insert(voter_did, registration);
                }
                "REVOKE_VOTER" => {
                    active.remove(&voter_did);
                }
                _ => {}
            }
        }
        Ok(active)
    }

    /// The jurisdiction a wallet votes in. An attested registration wins over a
    /// KYC approval because the registrar recorded it for election purposes;
    /// wallets that went through document KYC keep working unchanged.
    fn voter_jurisdiction(
        &self,
        kyc_ns: &str,
        registry_ns: &str,
        did: &str,
    ) -> Result<Option<Vec<String>>> {
        if let Some(registration) = self.active_voter_registrations(registry_ns)?.get(did) {
            if !registration.jurisdiction.is_empty() {
                return Ok(Some(registration.jurisdiction.clone()));
            }
        }
        let kyc_entries = self
            .storage
            .namespace_entries(&kyc_ns.to_string())
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        Ok(kyc_entries
            .iter()
            .rev()
            .find(|e| e.action == "APPROVE_KYC" && e.object_id == did)
            .and_then(|e| e.payload.get("jurisdiction_path").and_then(Value::as_array))
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .filter(|path| !path.is_empty()))
    }

    fn voter_registration_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let kyc_ns = config.get("kyc_namespace").and_then(Value::as_str).unwrap_or("identity.kyc").to_string();
        let registry_ns = entry.namespace.clone();
        // Attested enrolment replaces the identity document, so the attestation
        // itself has to come from an authorised registrar.
        self.civic_admin_gate(entry, config)?;
        let registrations = self.active_voter_registrations(&registry_ns)?;
        let voter_did = entry
            .payload
            .get("voter_did")
            .and_then(Value::as_str)
            .unwrap_or(entry.object_id.as_str())
            .trim()
            .to_owned();
        if voter_did.is_empty() {
            return Err(ProtocolError::ValidationFailed(
                "voter_registration_policy: payload.voter_did is required".into(),
            ));
        }
        let require_person_ref = config
            .get("require_person_ref")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match entry.action.as_str() {
            "REGISTER_VOTER" => {
                let jurisdiction: Vec<&str> = entry
                    .payload
                    .get("jurisdiction_path")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if jurisdiction.is_empty() {
                    return Err(ProtocolError::ValidationFailed(
                        "voter_registration_policy: payload.jurisdiction_path must list at least one level".into(),
                    ));
                }
                if registrations.contains_key(&voter_did) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "voter_registration_policy: '{}' is already registered; use UPDATE_JURISDICTION instead",
                        voter_did
                    )));
                }
                let person_ref = entry
                    .payload
                    .get("person_ref")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                if person_ref.is_none() && require_person_ref {
                    return Err(ProtocolError::ValidationFailed(
                        "voter_registration_policy: REGISTER_VOTER requires payload.person_ref (a registrar-issued reference to the attested person)".into(),
                    ));
                }
                if let Some(person_ref) = person_ref {
                    let kyc_refs = self.approved_person_refs(&kyc_ns)?;
                    if kyc_refs.iter().any(|(did, existing)| did != &voter_did && existing == person_ref) {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "voter_registration_policy: person reference '{}' already holds an approved KYC identity",
                            person_ref
                        )));
                    }
                    if registrations.iter().any(|(did, registration)| {
                        did != &voter_did && registration.person_ref.as_deref() == Some(person_ref)
                    }) {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "voter_registration_policy: person reference '{}' is already registered to another DID; one person holds one voter record",
                            person_ref
                        )));
                    }
                }
            }
            "UPDATE_JURISDICTION" => {
                if !registrations.contains_key(&voter_did) {
                    let kyc_entries = self.storage.namespace_entries(&kyc_ns).map_err(|e| ProtocolError::ValidationFailed(format!("kyc check: {}", e)))?;
                    if !kyc_entries.iter().any(|e| e.action == "APPROVE_KYC" && e.object_id == voter_did) {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "voter_registration_policy: '{}' is not registered; attest the voter first",
                            voter_did
                        )));
                    }
                }
                let new_path: Vec<&str> = entry
                    .payload
                    .get("new_jurisdiction_path")
                    .or_else(|| entry.payload.get("jurisdiction_path"))
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if new_path.is_empty() {
                    return Err(ProtocolError::ValidationFailed(
                        "voter_registration_policy: payload.new_jurisdiction_path must list at least one level".into(),
                    ));
                }
            }
            "REVOKE_VOTER" => {
                if !registrations.contains_key(&voter_did) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "voter_registration_policy: '{}' has no active registration to revoke",
                        voter_did
                    )));
                }
            }
            other => return Err(ProtocolError::ValidationFailed(format!("voter_registration_policy: unsupported action '{}'", other))),
        }
        Ok(())
    }
    fn voter_jurisdiction_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let kyc_ns = config.get("kyc_namespace").and_then(Value::as_str).unwrap_or("identity.kyc").to_string();
        let registry_ns = config.get("registry_namespace").and_then(Value::as_str).unwrap_or("civic.registry").to_string();
        let election_ns = config.get("election_namespace").and_then(Value::as_str).unwrap_or("civic.election").to_string();
        let voter_path = self.voter_jurisdiction(&kyc_ns, &registry_ns, &entry.author)?;
        let voter_path = match voter_path {
            Some(path) => path,
            None => {
                return Err(ProtocolError::ValidationFailed(format!(
                    "voter_jurisdiction_policy: voter '{}' has no attested registration with jurisdiction in {} and no approved KYC with jurisdiction in {}",
                    entry.author, registry_ns, kyc_ns
                )))
            }
        };
        let election_id = entry.payload.get("election_id").and_then(Value::as_str).ok_or_else(|| ProtocolError::ValidationFailed("voter_jurisdiction_policy: payload.election_id is required".into()))?;
        let election_entries = self.storage.namespace_entries(&election_ns).map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        election_entries.iter().find(|e| e.action == "OPEN_ELECTION" && e.object_id == election_id).ok_or_else(|| ProtocolError::ValidationFailed(format!("voter_jurisdiction_policy: election '{}' not found", election_id)))?;
        let (_, races) = self.reconstruct_election(election_id)?;
        let race_ids: Vec<String> = if entry.payload.get("enc_ballot").is_some() {
            entry.payload.get("race_ids").and_then(Value::as_array).map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
        } else {
            // Cleartext selections are objects: {"race_id": ..., "candidate_ids": [...]}.
            // Reading them as strings left the list empty, which skipped the
            // jurisdiction check entirely.
            entry.payload.get("selections").and_then(Value::as_array)
                .map(|arr| arr.iter()
                    .filter_map(|selection| selection.get("race_id").and_then(Value::as_str).map(String::from))
                    .collect())
                .unwrap_or_default()
        };
        for race_id in &race_ids {
            let race = races.iter().find(|r| r.get("race_id").and_then(Value::as_str) == Some(race_id));
            let race_jurisdiction: Vec<String> = race.and_then(|r| r.get("jurisdiction").and_then(Value::as_array)).map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            if !race_jurisdiction.is_empty() {
                let matches = race_jurisdiction.iter().zip(voter_path.iter()).all(|(r, v)| r == v);
                if !matches {
                    return Err(ProtocolError::ValidationFailed(format!("voter_jurisdiction_policy: voter jurisdiction {:?} does not match race '{}' jurisdiction {:?}", voter_path, race_id, race_jurisdiction)));
                }
            }
        }
        Ok(())
    }
    fn election_ballot_policy(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let election_ns = config
            .get("election_namespace")
            .and_then(Value::as_str)
            .unwrap_or("civic.election");

        if entry.action != "CAST_BALLOT" {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_ballot_policy: unsupported action '{}' (expected CAST_BALLOT)",
                entry.action
            )));
        }

        let election_id = entry
            .payload
            .get("election_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(
                    "election_ballot_policy: payload.election_id is required".into(),
                )
            })?;

        let selections: Vec<&Value> = if entry.payload.get("enc_ballot").is_some() {
            // Post-quantum encrypted ballot: selections are sealed under the
            // election tally keyring (X25519 + ML-KEM-768 hybrid wrap), so the
            // ledger can only validate the wrap metadata. Race and candidate
            // rules are enforced at tally time by the console that holds the
            // tally keys.
            self.validate_pq_ballot_wrap(entry)?;
            Vec::new()
        } else {
            entry
                .payload
                .get("selections")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "election_ballot_policy: payload.selections array is required".into(),
                    )
                })?
                .iter()
                .collect()
        };

        let election_entries = self
            .storage
            .namespace_entries(&election_ns.to_string())
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;

        let election_entry = election_entries
            .iter()
            .find(|e| e.action == "OPEN_ELECTION" && e.object_id == election_id)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "election_ballot_policy: election '{}' is not open or does not exist",
                    election_id
                ))
            })?;

        let is_closed = election_entries
            .iter()
            .any(|e| e.action == "CLOSE_ELECTION" && e.object_id == election_id);
        if is_closed {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_ballot_policy: election '{}' has been closed",
                election_id
            )));
        }

        let races: Vec<Value> = if selections.is_empty() {
            Vec::new()
        } else {
            election_entry
                .payload
                .get("races")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "election_ballot_policy: election payload missing races array".into(),
                    )
                })?
                .clone()
        };

        for selection in selections {
            let race_id = selection
                .get("race_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(
                        "election_ballot_policy: each selection requires a race_id".into(),
                    )
                })?;

            let race = races.iter().find(|r| {
                r.get("race_id").and_then(Value::as_str) == Some(race_id)
            });
            let race = race.ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "election_ballot_policy: race '{}' not found in election '{}'",
                    race_id, election_id
                ))
            })?;

            let candidate_ids: Vec<String> = selection
                .get("candidate_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            let max_selections = race
                .get("max_selections")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;

            if candidate_ids.len() > max_selections {
                return Err(ProtocolError::ValidationFailed(format!(
                    "election_ballot_policy: race '{}' allows {} selections but {} were given",
                    race_id, max_selections, candidate_ids.len()
                )));
            }

            let valid_candidate_ids: std::collections::HashSet<&str> = race
                .get("candidates")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("candidate_id").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();

            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for cid in &candidate_ids {
                if !valid_candidate_ids.contains(cid.as_str()) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "election_ballot_policy: candidate '{}' not valid for race '{}'",
                        cid, race_id
                    )));
                }
                if !seen.insert(cid.as_str()) {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "election_ballot_policy: duplicate candidate '{}' in race '{}'",
                        cid, race_id
                    )));
                }
            }
        }

        let ballot_ns = entry.namespace.clone();
        let ballot_entries = self
            .storage
            .namespace_entries(&ballot_ns)
            .map_err(|e| ProtocolError::ValidationFailed(e.to_string()))?;
        let already_voted = ballot_entries.iter().any(|e| {
            e.action == "CAST_BALLOT"
                && e.author == entry.author
                && e.payload
                    .get("election_id")
                    .and_then(Value::as_str)
                    == Some(election_id)
        });
        if already_voted {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_ballot_policy: wallet {} has already cast a ballot for election '{}'",
                entry.author, election_id
            )));
        }

        // One ballot per verified person per election, mirroring the proposal
        // model: extra wallets held by the same person cannot vote again.
        let kyc_ns = config
            .get("kyc_namespace")
            .and_then(Value::as_str)
            .unwrap_or("identity.kyc");
        let registry_ns = config
            .get("registry_namespace")
            .and_then(Value::as_str)
            .unwrap_or("civic.registry");
        let require_registration = config
            .get("require_registration")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let person_refs = self.verified_person_refs(kyc_ns, registry_ns)?;
        if require_registration && !person_refs.contains_key(&entry.author) {
            return Err(ProtocolError::ValidationFailed(format!(
                "election_ballot_policy: wallet {} has no approved identity or attested registration; only verified voters may vote",
                entry.author
            )));
        }
        if let Some(person_ref) = person_refs.get(&entry.author) {
            let duplicate_person = ballot_entries.iter().any(|prior| {
                prior.action == "CAST_BALLOT"
                    && prior.payload.get("election_id").and_then(Value::as_str)
                        == Some(election_id)
                    && prior.author != entry.author
                    && person_refs.get(&prior.author) == Some(person_ref)
            });
            if duplicate_person {
                return Err(ProtocolError::ValidationFailed(format!(
                    "election_ballot_policy: this person has already voted in election '{}' from another wallet; one vote per verified person",
                    election_id
                )));
            }
        }

        Ok(())
    }

    /// Validates the hybrid (post-quantum) ballot wrap fields the ledger can
    /// check without decrypting: presence, encoding, and algorithm pinning.
    /// The selections themselves stay sealed; candidate and selection-count
    /// rules are enforced at tally time by the console that holds the
    /// election tally keyring.
    fn validate_pq_ballot_wrap(&self, entry: &LedgerEntry) -> Result<()> {
        let prefix = "election_ballot_policy";
        let require_str = |field: &str| -> Result<&str> {
            entry
                .payload
                .get(field)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    ProtocolError::ValidationFailed(format!(
                        "{prefix}: encrypted ballot requires a non-empty payload.{field}"
                    ))
                })
        };
        let is_hex = |value: &str| -> bool {
            !value.is_empty() && value.len() % 2 == 0 && value.bytes().all(|b| b.is_ascii_hexdigit())
        };

        let race_ids = entry
            .payload
            .get("race_ids")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "{prefix}: encrypted ballot requires payload.race_ids"
                ))
            })?;
        if race_ids.is_empty() {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: encrypted ballot must list at least one race_id"
            )));
        }
        if race_ids.iter().any(|v| v.as_str().is_none()) {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: payload.race_ids entries must be strings"
            )));
        }

        let epk = require_str("epk")?;
        if epk.len() != 64 || !is_hex(epk) {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: payload.epk must be 32-byte hex (ephemeral X25519 public key)"
            )));
        }

        // Hybrid wrap wire blob: version (1) || wrap nonce (24) ||
        // ML-KEM-768 ciphertext (1088) || wrapped DEK (32 + 16 tag).
        const WRAP_WIRE_BYTES: usize = 1 + 24 + 1088 + 32 + 16;
        let wrapped_dek = require_str("wrapped_dek")?;
        if wrapped_dek.len() != WRAP_WIRE_BYTES * 2 || !is_hex(wrapped_dek) {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: payload.wrapped_dek must be hex of a {WRAP_WIRE_BYTES}-byte hybrid wrap (version, nonce, ML-KEM-768 ciphertext, wrapped DEK)"
            )));
        }

        require_str("enc_ballot")?;

        let wrap_version = entry
            .payload
            .get("wrap_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "{prefix}: encrypted ballot requires numeric payload.wrap_version"
                ))
            })?;
        if wrap_version != 2 {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: unsupported ballot wrap_version {wrap_version} (expected 2)"
            )));
        }

        let kem_algorithm = require_str("kem_algorithm")?;
        if kem_algorithm != "x25519-mlkem768-hkdfsha256-xchacha20poly1305" {
            return Err(ProtocolError::ValidationFailed(format!(
                "{prefix}: unsupported ballot kem_algorithm '{kem_algorithm}'"
            )));
        }

        require_str("wrap_context")?;
        require_str("reader_id")?;
        Ok(())
    }

    pub fn validate_entry_submission(&self, entry: &LedgerEntry) -> Result<()> {
        if let Some(genesis) = self.storage.get_block(0)? {
            if entry.timestamp < genesis.header.timestamp {
                return Err(ProtocolError::ValidationFailed(format!(
                    "entry timestamp {} precedes chain genesis {}; correct the client clock and resubmit",
                    entry.timestamp, genesis.header.timestamp
                )));
            }
        }
        self.validate_entry(entry)?;
        let requires_signature = self
            .namespace_rules
            .read()
            .get(&entry.namespace)
            .map(|ruleset| {
                ruleset
                    .validators
                    .iter()
                    .any(|rule| {
                        rule.name == "require_signature" || rule.name == "require_signature_scheme"
                    })
            })
            .unwrap_or(false);
        if requires_signature {
            self.verify_submission_signature(entry)?;
        }
        Ok(())
    }

    fn verify_submission_signature(&self, entry: &LedgerEntry) -> Result<()> {
        let (scheme, signature_payload) =
            split_signature_scheme(&entry.signature).map_err(|err| {
                ProtocolError::ValidationFailed(format!("invalid signature encoding: {err}"))
            })?;
        let signing_message = entry_signing_message(entry);

        match self.resolve_submission_verifying_key(entry, scheme)? {
            ResolvedSubmissionKey::Ed25519(verifying_key) => {
                let signature =
                    parse_signature_for_scheme(SignatureScheme::Ed25519, signature_payload)
                        .map_err(|err| {
                            ProtocolError::ValidationFailed(format!(
                                "invalid submission signature: {err}"
                            ))
                        })?;
                if !verify_signature(&verifying_key, signing_message.as_bytes(), &signature) {
                    return Err(ProtocolError::ValidationFailed(
                        "signature verification failed for submission entry".to_string(),
                    ));
                }
            }
            ResolvedSubmissionKey::Hybrid(verifying_key) => {
                citizen_pqsign::verify_hybrid(
                    &verifying_key,
                    ENTRY_SIGNING_DOMAIN_V2,
                    signing_message.as_bytes(),
                    &entry.signature,
                )
                .map_err(|err| {
                    ProtocolError::ValidationFailed(format!(
                        "hybrid signature verification failed for submission entry: {err}"
                    ))
                })?;
            }
        }
        Ok(())
    }

    fn resolve_submission_verifying_key(
        &self,
        entry: &LedgerEntry,
        scheme: SignatureScheme,
    ) -> Result<ResolvedSubmissionKey> {
        match scheme {
            SignatureScheme::Ed25519 => {
                if let Some(public_key_hex) =
                    entry.payload.get("author_public_key").and_then(Value::as_str)
                {
                    return parse_verifying_key(public_key_hex)
                        .map(ResolvedSubmissionKey::Ed25519)
                        .map_err(|err| {
                            ProtocolError::ValidationFailed(format!(
                                "invalid payload.author_public_key: {err}"
                            ))
                        });
                }

                if let Some(encoded_key) = entry.author.strip_prefix("did:key:") {
                    let hex_key = encoded_key
                        .strip_prefix("ed25519:")
                        .or_else(|| encoded_key.strip_prefix("x25519:"))
                        .unwrap_or(encoded_key);
                    return parse_verifying_key(hex_key)
                        .map(ResolvedSubmissionKey::Ed25519)
                        .map_err(|err| {
                            ProtocolError::ValidationFailed(format!(
                                "invalid did:key author public key: {err}"
                            ))
                        });
                }

                if let Some(key) = self.key_registry.get(&entry.author) {
                    return Ok(ResolvedSubmissionKey::Ed25519(key));
                }

                Err(ProtocolError::ValidationFailed(
                    "unable to resolve verifying key for submission; provide payload.author_public_key, use did:key author, or register author in validator key registry".to_string(),
                ))
            }
            SignatureScheme::HybridEd25519MlDsa65 => {
                if let Some(public_key_hex) =
                    entry.payload.get("author_public_key").and_then(Value::as_str)
                {
                    return HybridVerifyingKey::from_public_key_hex(public_key_hex)
                        .map(ResolvedSubmissionKey::Hybrid)
                        .map_err(|err| {
                            ProtocolError::ValidationFailed(format!(
                                "invalid payload.author_public_key: {err}"
                            ))
                        });
                }

                let hybrid_prefix =
                    format!("did:key:{}:", SignatureScheme::HybridEd25519MlDsa65.as_label());
                if entry.author.starts_with(&hybrid_prefix) {
                    return HybridVerifyingKey::from_did(&entry.author)
                        .map(ResolvedSubmissionKey::Hybrid)
                        .map_err(|err| {
                            ProtocolError::ValidationFailed(format!(
                                "invalid did:key author public key: {err}"
                            ))
                        });
                }

                Err(ProtocolError::ValidationFailed(format!(
                    "unable to resolve hybrid verifying key for submission; provide payload.author_public_key or use a {hybrid_prefix} author"
                )))
            }
            SignatureScheme::SlhDsa128s => Err(ProtocolError::ValidationFailed(
                "signature scheme slhdsa-128s is not supported for submission verification yet"
                    .to_string(),
            )),
        }
    }

    fn require_signature_scheme(&self, entry: &LedgerEntry, config: &Value) -> Result<()> {
        let required_label = config.get("scheme").and_then(Value::as_str).ok_or_else(|| {
            ProtocolError::ValidationFailed(
                "require_signature_scheme rule requires a `scheme` string".to_string(),
            )
        })?;
        let required = SignatureScheme::parse_label(required_label)?;
        let (actual, _) = split_signature_scheme(&entry.signature)?;
        if actual != required {
            return Err(ProtocolError::ValidationFailed(format!(
                "namespace requires signature scheme '{}' but entry uses '{}'",
                required.as_label(),
                actual.as_label()
            )));
        }
        Ok(())
    }

    /// Store a submitted entry. This is the mempool path (API submission and
    /// gossip): it validates the entry and stores it so the block builder can
    /// pick it up, but governance side effects wait for the commit. Applying
    /// them here would let a node activate a namespace from votes that never
    /// made it into a block, and diverge from every other validator.
    pub fn apply_entry(&self, entry: LedgerEntry) -> Result<()> {
        self.apply_entry_inner(entry, false)
    }

    fn apply_entry_inner(&self, entry: LedgerEntry, committed: bool) -> Result<()> {
        self.validate_entry(&entry)?;
        if committed && entry.namespace == GOVERNANCE_VOTE_NAMESPACE {
            self.apply_governance_entry(&entry)?;
        }
        self.storage.store_entry(entry)
    }

    /// Validate a governance proposal or vote entry. Runs inside block
    /// validation, so a vote that is not signed by an active validator, or that
    /// points at a proposal the chain has not committed, can never be included.
    fn validate_governance_entry(&self, entry: &LedgerEntry) -> Result<()> {
        match entry.action.as_str() {
            GOVERNANCE_PROPOSE_ACTION => {
                let payload: GovernanceProposePayload = parse_governance_payload(&entry.payload, &entry.action)?;
                if payload.proposal_id.trim().is_empty() || payload.proposal_id != entry.object_id
                {
                    return Err(ProtocolError::ValidationFailed(
                        "governance PROPOSE proposal_id must be non-empty and equal object_id"
                            .into(),
                    ));
                }
                if payload.rulesets.is_empty()
                    && payload.retire.is_empty()
                    && payload.grants.is_none()
                {
                    return Err(ProtocolError::ValidationFailed(
                        "governance PROPOSE needs a ruleset, a namespace to retire, or a grant map"
                            .into(),
                    ));
                }
                let mut seen = std::collections::BTreeSet::new();
                for ruleset in &payload.rulesets {
                    if ruleset.descriptor.namespace.trim().is_empty() {
                        return Err(ProtocolError::ValidationFailed(
                            "governance PROPOSE ruleset needs a namespace".into(),
                        ));
                    }
                    if ruleset.descriptor.namespace == GOVERNANCE_VOTE_NAMESPACE {
                        return Err(ProtocolError::ValidationFailed(
                            "governance cannot re-govern its own namespace".into(),
                        ));
                    }
                    if ruleset.descriptor.version == 0 {
                        return Err(ProtocolError::ValidationFailed(
                            "governance PROPOSE ruleset version must be at least 1".into(),
                        ));
                    }
                    if !seen.insert(ruleset.descriptor.namespace.clone()) {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "governance PROPOSE lists namespace {} twice",
                            ruleset.descriptor.namespace
                        )));
                    }
                }
                for namespace in &payload.retire {
                    if namespace.trim().is_empty() {
                        return Err(ProtocolError::ValidationFailed(
                            "governance PROPOSE retire entries must not be empty".into(),
                        ));
                    }
                    if namespace == GOVERNANCE_VOTE_NAMESPACE {
                        return Err(ProtocolError::ValidationFailed(
                            "governance cannot retire its own namespace".into(),
                        ));
                    }
                    if !seen.insert(namespace.clone()) {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "governance PROPOSE touches namespace {namespace} twice"
                        )));
                    }
                }
                if let Some(grants) = &payload.grants {
                    if grants.is_empty() {
                        return Err(ProtocolError::ValidationFailed(
                            "governance PROPOSE grants must not be empty".into(),
                        ));
                    }
                    for (group, nodes) in grants {
                        if group.trim().is_empty() {
                            return Err(ProtocolError::ValidationFailed(
                                "governance PROPOSE grant groups must be named".into(),
                            ));
                        }
                        if nodes.is_empty() {
                            return Err(ProtocolError::ValidationFailed(format!(
                                "governance PROPOSE grants group {group} no nodes"
                            )));
                        }
                        if nodes.iter().any(|node| node.trim().is_empty()) {
                            return Err(ProtocolError::ValidationFailed(format!(
                                "governance PROPOSE grants group {group} an empty node id"
                            )));
                        }
                    }
                }
                if payload.voting_ends_at <= entry.timestamp {
                    return Err(ProtocolError::ValidationFailed(
                        "governance PROPOSE voting_ends_at must be later than the proposal".into(),
                    ));
                }
                self.require_governance_validator(&entry.author).map(|_| ())
            }
            GOVERNANCE_VOTE_ACTION => {
                let vote = governance_vote_from_entry(entry)?;
                if vote.proposal_id != entry.object_id {
                    return Err(ProtocolError::ValidationFailed(
                        "governance VOTE proposal_id must equal object_id".into(),
                    ));
                }
                let validator = self.require_governance_validator(&vote.validator)?;
                verify_governance_vote(&vote, &validator)?;
                let proposal = self
                    .storage
                    .governance_proposals()?
                    .into_iter()
                    .find(|proposal| proposal.proposal_id == vote.proposal_id)
                    .ok_or_else(|| {
                        ProtocolError::ValidationFailed(format!(
                            "governance VOTE references unknown proposal {}",
                            vote.proposal_id
                        ))
                    })?;
                if proposal.cancelled {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "proposal {} is cancelled and accepts no more votes",
                        vote.proposal_id
                    )));
                }
                if let Some(voting_ends_at) = proposal.voting_ends_at {
                    if vote.cast_at > voting_ends_at {
                        return Err(ProtocolError::ValidationFailed(format!(
                            "voting period closed for proposal {} at {}",
                            vote.proposal_id,
                            voting_ends_at.timestamp()
                        )));
                    }
                }
                Ok(())
            }
            GOVERNANCE_CANCEL_ACTION => {
                let payload: GovernanceCancelPayload = parse_governance_payload(&entry.payload, &entry.action)?;
                if payload.proposal_id.trim().is_empty() || payload.proposal_id != entry.object_id
                {
                    return Err(ProtocolError::ValidationFailed(
                        "governance CANCEL proposal_id must be non-empty and equal object_id"
                            .into(),
                    ));
                }
                self.require_governance_validator(&entry.author)?;
                let known = self
                    .storage
                    .governance_proposals()?
                    .iter()
                    .any(|proposal| proposal.proposal_id == payload.proposal_id);
                if !known {
                    return Err(ProtocolError::ValidationFailed(format!(
                        "governance CANCEL references unknown proposal {}",
                        payload.proposal_id
                    )));
                }
                Ok(())
            }
            other => Err(ProtocolError::ValidationFailed(format!(
                "namespace {GOVERNANCE_VOTE_NAMESPACE} accepts PROPOSE, VOTE and CANCEL actions, not {other}"
            ))),
        }
    }

    fn require_governance_validator(&self, validator_id: &str) -> Result<ValidatorMetadata> {
        let snapshot = self.storage.latest_validator_set()?.ok_or_else(|| {
            ProtocolError::ValidationFailed(
                "no validator set is recorded yet; governance entries cannot be validated".into(),
            )
        })?;
        let validator = snapshot.validators.get(validator_id).ok_or_else(|| {
            ProtocolError::ValidationFailed(format!(
                "{validator_id} is not a validator in the active set"
            ))
        })?;
        if validator.status != ValidatorStatus::Active {
            return Err(ProtocolError::ValidationFailed(format!(
                "{validator_id} is not active and cannot act on governance"
            )));
        }
        Ok(validator.clone())
    }

    /// Record a committed governance entry. Proposals are kept as they were
    /// proposed; votes are tallied and, once the validator-set quorum approves,
    /// the proposed ruleset is activated. Pure function of committed entries, so
    /// replay on another node activates the same namespaces.
    fn apply_governance_entry(&self, entry: &LedgerEntry) -> Result<()> {
        match entry.action.as_str() {
            GOVERNANCE_PROPOSE_ACTION => {
                let existing = self
                    .storage
                    .governance_proposals()?
                    .into_iter()
                    .find(|proposal| proposal.proposal_id == entry.object_id);
                if let Some(existing) = existing {
                    if existing.payload == entry.payload {
                        return Ok(());
                    }
                    return Err(ProtocolError::ValidationFailed(format!(
                        "proposal {} was already committed with a different ruleset",
                        entry.object_id
                    )));
                }
                let payload: GovernanceProposePayload = parse_governance_payload(&entry.payload, &entry.action)?;
                let grants_pending = payload.grants.is_some();
                let mut namespaces: Vec<String> = payload
                    .rulesets
                    .iter()
                    .map(|ruleset| ruleset.descriptor.namespace.clone())
                    .collect();
                for namespace in &payload.retire {
                    if !namespaces.contains(namespace) {
                        namespaces.push(namespace.clone());
                    }
                }
                let retire = payload.retire.clone();
                let voting_ends_at = payload.voting_ends_at;
                // A proposal supersedes every earlier pending proposal that
                // shares any of its namespaces, so only the newest text per
                // namespace can be voted into effect.
                for mut existing in self.storage.governance_proposals()? {
                    if existing.proposal_id == entry.object_id || existing.cancelled {
                        continue;
                    }
                    let shared = proposal_namespaces(&existing)
                        .iter()
                        .any(|namespace| namespaces.contains(namespace));
                    // Two live grant maps would be ambiguous, so a new grants
                    // decision supersedes any pending one.
                    let supersedes_grants =
                        grants_pending && proposal_grants(&existing).is_some();
                    if shared || supersedes_grants {
                        existing.cancelled = true;
                        debug!(
                            superseded = %existing.proposal_id,
                            "older proposal superseded"
                        );
                        self.storage.track_governance_proposal(existing)?;
                    }
                }
                let proposal = GovernanceProposal {
                    proposal_id: entry.object_id.clone(),
                    proposal_type: GovernanceAction::UpdateParameter(
                        "namespace_activation".into(),
                        json!({
                            "namespaces": namespaces,
                            "retire": retire,
                            "voting_ends_at": voting_ends_at
                        }),
                    ),
                    author: entry.author.clone(),
                    payload: entry.payload.clone(),
                    submitted_at: chrono::DateTime::from_timestamp(entry.timestamp, 0)
                        .unwrap_or_else(chrono::Utc::now),
                    voting_period_secs: voting_ends_at.saturating_sub(entry.timestamp).max(0)
                        as u64,
                    voting_ends_at: chrono::DateTime::from_timestamp(voting_ends_at, 0),
                    cancelled: false,
                };
                self.storage.track_governance_proposal(proposal)
            }
            GOVERNANCE_VOTE_ACTION => {
                let vote = governance_vote_from_entry(entry)?;
                let proposal_id = vote.proposal_id.clone();
                self.storage.track_governance_vote(vote)?;
                self.evaluate_governance_vote(&proposal_id, entry.timestamp)
            }
            GOVERNANCE_CANCEL_ACTION => {
                let proposal = self
                    .storage
                    .governance_proposals()?
                    .into_iter()
                    .find(|proposal| proposal.proposal_id == entry.object_id);
                let Some(mut proposal) = proposal else {
                    return Ok(());
                };
                if proposal.cancelled {
                    return Ok(());
                }
                proposal.cancelled = true;
                self.storage.track_governance_proposal(proposal)
            }
            _ => Ok(()),
        }
    }

    fn evaluate_governance_vote(&self, proposal_id: &str, applied_at: i64) -> Result<()> {
        let Some(snapshot) = self.storage.latest_validator_set()? else {
            return Ok(());
        };
        let votes = self.storage.governance_votes(proposal_id)?;
        let quorum = quorum_threshold(snapshot.validators.len(), snapshot.quorum_bps);
        let approvals = votes
            .iter()
            .filter(|vote| vote.vote == VoteChoice::Yes)
            .count();
        if votes.len() < quorum || approvals < quorum {
            debug!(
                proposal_id,
                votes = votes.len(),
                approvals,
                quorum,
                "governance quorum not reached"
            );
            return Ok(());
        }
        let Some(proposal) = self
            .storage
            .governance_proposals()?
            .into_iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
        else {
            return Ok(());
        };
        if proposal.cancelled {
            debug!(proposal_id, "proposal is cancelled; not activating");
            return Ok(());
        }
        let payload: GovernanceProposePayload =
            parse_governance_payload(&proposal.payload, GOVERNANCE_PROPOSE_ACTION).map_err(
                |err| {
                    ProtocolError::ValidationFailed(format!(
                        "approved proposal {proposal_id} carries an invalid payload: {err}"
                    ))
                },
            )?;
        for ruleset in payload.rulesets {
            self.activate_namespace(ruleset)?;
        }
        for namespace in payload.retire {
            self.retire_namespace(&namespace, proposal_id, applied_at)?;
        }
        if let Some(grants) = payload.grants {
            let mut canonical: std::collections::BTreeMap<String, Vec<String>> =
                std::collections::BTreeMap::new();
            for (group, nodes) in grants {
                // Sorted and deduplicated so the recorded map (and the digest
                // the coordinator anchors) is identical on every validator.
                let nodes: Vec<String> = nodes
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                canonical.insert(group, nodes);
            }
            let groups = canonical.len();
            self.storage
                .record_governance_grants(citizen_types::GovernanceGrants {
                    grants: canonical,
                    proposal_id: proposal_id.to_string(),
                    approved_at: applied_at,
                })?;
            tracing::info!(proposal_id, groups, "group grants recorded by governance");
        }
        Ok(())
    }

    /// Register a ruleset at runtime and persist it so a restart rehydrates it.
    /// Callers derive the ruleset from committed governance entries, which keeps
    /// activation deterministic across validators and across replays.
    pub fn activate_namespace(&self, ruleset: NamespaceRuleset) -> Result<()> {
        let namespace = ruleset.descriptor.namespace.clone();
        self.namespace_rules
            .write()
            .insert(namespace.clone(), ruleset.clone());
        self.storage.upsert_namespace(ruleset.descriptor.clone())?;
        self.storage.upsert_namespace_ruleset(ruleset)?;
        tracing::info!(namespace = %namespace, "namespace activated by governance");
        Ok(())
    }

    /// Remove a namespace and record a tombstone naming the decision that
    /// retired it. Committed entries stay as history; the namespace simply
    /// refuses new entries. Callers derive the decision from committed
    /// governance entries, so every validator retires the same namespaces with
    /// the same tombstone.
    pub fn retire_namespace(
        &self,
        namespace: &str,
        proposal_id: &str,
        retired_at: i64,
    ) -> Result<()> {
        self.namespace_rules.write().remove(namespace);
        self.storage.remove_namespace(namespace)?;
        self.storage
            .record_namespace_retirement(citizen_types::NamespaceRetirement {
                namespace: namespace.to_string(),
                proposal_id: proposal_id.to_string(),
                retired_at,
            })?;
        tracing::info!(namespace = %namespace, proposal_id, "namespace retired by governance");
        Ok(())
    }

    /// The group grant map the latest approved governance decision recorded.
    pub fn governance_grants(&self) -> Result<Option<citizen_types::GovernanceGrants>> {
        self.storage.governance_grants()
    }

    /// Tombstones for namespaces governance has retired.
    pub fn namespace_retirements(&self) -> Result<Vec<citizen_types::NamespaceRetirement>> {
        self.storage.namespace_retirements()
    }

    /// Pair a retirement tombstone with the entries the namespace produced
    /// before it closed. The history stays readable after retirement; only new
    /// entries are refused.
    pub fn retired_namespace_history(
        &self,
        namespace: &str,
    ) -> Result<(
        Option<citizen_types::NamespaceRetirement>,
        Vec<LedgerEntry>,
    )> {
        let retirement = self
            .storage
            .namespace_retirements()?
            .into_iter()
            .find(|retirement| retirement.namespace == namespace);
        let entries = self.storage.namespace_entries(&namespace.to_string())?;
        Ok((retirement, entries))
    }

    pub fn update_validator_set(&self, snapshot: ValidatorSetSnapshot) -> Result<()> {
        for (validator_id, meta) in &snapshot.validators {
            let key = parse_verifying_key(&meta.public_key)?;
            self.key_registry.insert(validator_id.clone(), key);
            if let Some(hybrid_public_key) = &meta.hybrid_public_key {
                let hybrid_key = citizen_pqsign::HybridVerifyingKey::from_public_key_hex(
                    hybrid_public_key,
                )
                .map_err(|err| {
                    ProtocolError::ValidationFailed(format!(
                        "invalid hybrid validator public key for {validator_id}: {err}"
                    ))
                })?;
                self.key_registry
                    .insert_hybrid(validator_id.clone(), hybrid_key);
            }
        }
        self.storage.store_validator_set(snapshot)
    }

    pub fn track_governance(&self, proposal: GovernanceProposal) -> Result<()> {
        self.storage.track_governance_proposal(proposal)
    }

    pub fn governance_proposals(&self) -> Result<Vec<GovernanceProposal>> {
        self.storage.governance_proposals()
    }

    /// Committed votes for one proposal, in validator order. Used by the
    /// operator surface and by the governance E2E to show tallies.
    pub fn governance_votes(&self, proposal_id: &str) -> Result<Vec<GovernanceVote>> {
        self.storage.governance_votes(proposal_id)
    }

    pub fn storage(&self) -> Arc<S> {
        Arc::clone(&self.storage)
    }
}

fn parse_governance_payload<T: serde::de::DeserializeOwned>(
    payload: &Value,
    action: &str,
) -> Result<T> {
    serde_json::from_value(payload.clone()).map_err(|err| {
        ProtocolError::ValidationFailed(format!(
            "invalid governance {action} payload: {err}"
        ))
    })
}

/// The grant map a governance proposal would record, when it carries one.
fn proposal_grants(
    proposal: &GovernanceProposal,
) -> Option<std::collections::BTreeMap<String, Vec<String>>> {
    parse_governance_payload::<GovernanceProposePayload>(
        &proposal.payload,
        GOVERNANCE_PROPOSE_ACTION,
    )
    .ok()
    .and_then(|payload| payload.grants)
}

/// The namespaces a governance proposal would activate, when it carries any.
fn proposal_namespaces(proposal: &GovernanceProposal) -> Vec<String> {
    parse_governance_payload::<GovernanceProposePayload>(
        &proposal.payload,
        GOVERNANCE_PROPOSE_ACTION,
    )
    .map(|payload| {
        let mut namespaces: Vec<String> = payload
            .rulesets
            .into_iter()
            .map(|ruleset| ruleset.descriptor.namespace)
            .collect();
        for namespace in payload.retire {
            if !namespaces.contains(&namespace) {
                namespaces.push(namespace);
            }
        }
        namespaces
    })
    .unwrap_or_default()
}

/// Rebuild the signed vote from a committed `governance.vote` VOTE entry.
fn governance_vote_from_entry(entry: &LedgerEntry) -> Result<GovernanceVote> {
    let payload: GovernanceVoteEntryPayload =
        parse_governance_payload(&entry.payload, &entry.action)?;
    if payload.proposal_id.trim().is_empty() {
        return Err(ProtocolError::ValidationFailed(
            "governance VOTE requires a non-empty payload.proposal_id".into(),
        ));
    }
    if payload.signature.trim().is_empty() {
        return Err(ProtocolError::ValidationFailed(
            "governance VOTE requires payload.signature".into(),
        ));
    }
    Ok(GovernanceVote {
        proposal_id: payload.proposal_id,
        validator: entry.author.clone(),
        vote: payload.choice,
        signature: payload.signature,
        cast_at: payload.cast_at,
    })
}

/// A governance vote is valid only when signed by the validator it names, over
/// the canonical vote message. Ed25519 keys come from the validator set;
/// hybrid keys use the same domain the governance engine uses.
fn verify_governance_vote(vote: &GovernanceVote, validator: &ValidatorMetadata) -> Result<()> {
    let (scheme, signature_payload) = split_signature_scheme(&vote.signature).map_err(|err| {
        ProtocolError::ValidationFailed(format!(
            "invalid governance vote signature encoding for {}: {err}",
            vote.validator
        ))
    })?;
    let message = governance_vote_message(vote);
    match scheme {
        SignatureScheme::Ed25519 => {
            let verifying_key = parse_verifying_key(&validator.public_key).map_err(|err| {
                ProtocolError::ValidationFailed(format!(
                    "invalid validator public key for {}: {err}",
                    vote.validator
                ))
            })?;
            let signature =
                parse_signature_for_scheme(SignatureScheme::Ed25519, signature_payload).map_err(
                    |err| {
                        ProtocolError::ValidationFailed(format!(
                            "invalid governance vote signature for {}: {err}",
                            vote.validator
                        ))
                    },
                )?;
            if !verify_signature(&verifying_key, message.as_bytes(), &signature) {
                return Err(ProtocolError::ValidationFailed(format!(
                    "governance vote signature did not verify for {}",
                    vote.validator
                )));
            }
        }
        SignatureScheme::HybridEd25519MlDsa65 => {
            let hybrid_public_key = validator.hybrid_public_key.as_deref().ok_or_else(|| {
                ProtocolError::ValidationFailed(format!(
                    "vote signature scheme {} requires a hybrid public key for {}",
                    scheme.as_label(),
                    vote.validator
                ))
            })?;
            let verifying_key =
                HybridVerifyingKey::from_public_key_hex(hybrid_public_key).map_err(|err| {
                    ProtocolError::ValidationFailed(format!(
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
                ProtocolError::ValidationFailed(format!(
                    "governance vote signature did not verify for {}: {err}",
                    vote.validator
                ))
            })?;
        }
        SignatureScheme::SlhDsa128s => {
            return Err(ProtocolError::ValidationFailed(format!(
                "vote signature scheme {} is not supported for governance votes",
                scheme.as_label()
            )));
        }
    }
    Ok(())
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|key| {
                    let encoded_key =
                        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
                    let encoded_value = canonical_json(&map[*key]);
                    format!("{encoded_key}:{encoded_value}")
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let encoded_items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", encoded_items.join(","))
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    }
}

/// A [`WasmHost`] implementation that bridges WASM host functions to the
/// Citizen ledger storage. All operations are deterministic — given the same
/// entry and state, they return the same result.
struct LedgerWasmHost<S: LedgerStorage + 'static> {
    storage: Arc<S>,
    engine: Option<Arc<ExecutionEngine>>,
    call_depth: u32,
    max_call_depth: u32,
    cross_call_gas_limit: u64,
    module_id: Option<String>,
}

impl<S: LedgerStorage + 'static> WasmHost for LedgerWasmHost<S> {
    fn read_namespace_entry(
        &self,
        namespace: &str,
        entry_id: &str,
    ) -> std::result::Result<Option<String>, ExecutionError> {
        let entries = self
            .storage
            .namespace_entries(&namespace.to_string())
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;

        for entry in &entries {
            if entry.object_id == entry_id
                || entry.entry_id.to_string() == entry_id
            {
                return Ok(Some(
                    serde_json::to_string(&entry.payload)
                        .map_err(|e| ExecutionError::SerializationError(e.to_string()))?,
                ));
            }
        }
        Ok(None)
    }

    fn write_namespace_entry(
        &self,
        namespace: &str,
        payload_json: &str,
    ) -> std::result::Result<String, ExecutionError> {
        // Parse payload to extract object_id (required) and action (optional)
        let payload: serde_json::Value = serde_json::from_str(payload_json)
            .map_err(|e| ExecutionError::SerializationError(format!("invalid payload JSON: {e}")))?;

        let object_id = payload
            .get("object_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ExecutionError::HostError("payload must include string field 'object_id'".into())
            })?;

        let action = payload
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("MODULE_WRITE");

        let entry_payload = payload
            .get("payload")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        let module_id = self.module_id.as_deref().unwrap_or("unknown");

        let canonical =
            format!("MODULE_WRITE\n{namespace}\n{object_id}\n{action}\n{entry_payload}");
        let commitment = hex::encode(Sha256::digest(canonical.as_bytes()));

        // Time-ordered (v7) entry ids keep RocksDB byte-order scans
        // chronological, so "latest state write" reads are deterministic.
        let entry_id = Uuid::now_v7();
        let receipt = serde_json::json!({
            "entry_id": entry_id,
            "namespace": namespace,
            "action": action,
            "object_id": object_id,
            "author": format!("system.execution#{module_id}"),
        });

        let entry = citizen_types::LedgerEntry {
            entry_id,
            namespace: namespace.to_string(),
            action: action.into(),
            object_id: object_id.into(),
            payload: entry_payload,
            privacy_flag: false,
            privacy_mode: citizen_types::PrivacyMode::None,
            payload_commitment: None,
            ciphertext_hex: None,
            nonce_hex: None,
            salt_hex: None,
            kdf_params: None,
            consent_receipt: None,
            authorized_readers: vec![],
            custodian_policy_id: None,
            field_reader_acls: BTreeMap::new(),
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            author: format!("system.execution#{module_id}"),
            signature: commitment,
            timestamp: chrono::Utc::now().timestamp(),
        };
        self.storage
            .store_entry(entry)
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;

        Ok(serde_json::to_string(&receipt)
            .map_err(|e| ExecutionError::SerializationError(e.to_string()))?)
    }

    fn verify_signature(
        &self,
        signer_did: &str,
        message_hex: &str,
        signature_hex: &str,
    ) -> std::result::Result<bool, ExecutionError> {
        // Modules may pass the signed message either hex-encoded or as raw
        // UTF-8; accept both encodings and verify against the same signature.
        let message_bytes = hex::decode(message_hex)
            .map(|bytes| bytes)
            .unwrap_or_else(|_| message_hex.as_bytes().to_vec());
        let (scheme, signature_payload) = split_signature_scheme(signature_hex)
            .map_err(|e| ExecutionError::HostError(format!("invalid signature encoding: {e}")))?;
        let sig = parse_signature_for_scheme(scheme, signature_payload)
            .map_err(|e| ExecutionError::HostError(format!("invalid signature: {e}")))?;

        let hex_key = signer_did
            .strip_prefix("did:key:ed25519:")
            .unwrap_or(signer_did);
        let pubkey = parse_verifying_key(hex_key)
            .map_err(|e| ExecutionError::HostError(format!("invalid DID: {e}")))?;

        Ok(pubkey.verify_strict(&message_bytes, &sig).is_ok())
    }

    fn verify_signature_with_key(
        &self,
        signer_did: &str,
        message_hex: &str,
        signature_hex: &str,
        hybrid_public_key_hex: &str,
    ) -> std::result::Result<bool, ExecutionError> {
        // Contract admin actions sign a fixed domain so a signature over an
        // admin message can never be replayed as a login or a ledger entry.
        const CONTRACT_SIGNING_DOMAIN: &str = "citizen.contract.v1";
        let message_bytes = hex::decode(message_hex)
            .unwrap_or_else(|_| message_hex.as_bytes().to_vec());
        let verifying_key =
            citizen_pqsign::HybridVerifyingKey::from_public_key_hex(hybrid_public_key_hex)
                .map_err(|e| {
                    ExecutionError::HostError(format!("invalid hybrid public key: {e}"))
                })?;
        // Bind the post-quantum half to the classical identity: the embedded
        // Ed25519 key has to be the one the DID names.
        let did_key = signer_did
            .strip_prefix("did:key:ed25519:")
            .unwrap_or(signer_did)
            .to_lowercase();
        let bound_key = verifying_key.public_key_hex();
        if bound_key.len() != 3968 || bound_key[..64] != did_key {
            return Ok(false);
        }
        Ok(citizen_pqsign::verify_hybrid(
            &verifying_key,
            CONTRACT_SIGNING_DOMAIN,
            &message_bytes,
            signature_hex,
        )
        .is_ok())
    }

    fn check_governance_approval(
        &self,
        proposal_id: &str,
    ) -> std::result::Result<bool, ExecutionError> {
        // Security: fail closed.  A merely-submitted proposal must never be
        // treated as approved.  We check for an explicit APPROVED marker
        // entry in the governance namespace.  If no such entry exists we
        // return false regardless of whether the proposal is registered.
        let entries = self
            .storage
            .namespace_entries(&"governance".to_string())
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;

        Ok(entries.iter().any(|e| {
            e.object_id == proposal_id && e.action == "APPROVED"
        }))
    }

    fn current_block_height(&self) -> std::result::Result<u64, ExecutionError> {
        self.storage
            .latest_height()
            .map_err(|e| ExecutionError::HostError(e.to_string()))
    }

    fn load_module_bytecode(
        &self,
        module_id: &str,
    ) -> std::result::Result<Vec<u8>, ExecutionError> {
        const MAX_BYTECODE_BYTES: usize = 1_048_576; // 1 MB

        let entries = self
            .storage
            .namespace_entries(&"execution.module".to_string())
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;

        for entry in entries.iter().rev() {
            if entry.object_id == module_id && entry.action == "REGISTER_MODULE" {
                if let Some(b64) = entry.payload.get("wasm_bytes").and_then(|v| v.as_str()) {
                    if b64.len() > MAX_BYTECODE_BYTES {
                        return Err(ExecutionError::SecurityViolation(format!(
                            "module bytecode exceeds size limit: {} base64 chars (max {})",
                            b64.len(),
                            MAX_BYTECODE_BYTES
                        )));
                    }
                    use base64::Engine;
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            ExecutionError::HostError(format!("invalid base64 wasm: {e}"))
                        })?;
                    if decoded.len() > MAX_BYTECODE_BYTES {
                        return Err(ExecutionError::SecurityViolation(format!(
                            "module bytecode exceeds size limit: {} bytes (max {})",
                            decoded.len(),
                            MAX_BYTECODE_BYTES
                        )));
                    }
                    return Ok(decoded);
                }
            }
        }
        Err(ExecutionError::ModuleNotFound(module_id.to_string()))
    }

    fn store_state(
        &self,
        module_id: &str,
        key: &str,
        value: &str,
    ) -> std::result::Result<(), ExecutionError> {
        // Compute a tamper-evident commitment for the state entry.
        // This is not a cryptographic signature — it is a SHA-256 hash of the
        // canonical state payload that the namespace rules can verify.
        let canonical = format!("STATE_WRITE\n{module_id}\n{key}\n{value}");
        let commitment = hex::encode(Sha256::digest(canonical.as_bytes()));

        let entry = citizen_types::LedgerEntry {
            // v7: byte-ordered chronologically for deterministic latest-reads.
            entry_id: Uuid::now_v7(),
            namespace: "execution.module".into(),
            action: "STATE_WRITE".into(),
            object_id: module_id.to_string(),
            payload: serde_json::json!({
                // module_id lets peers validate gossiped state writes through
                // the wasm_runtime_policy (object_id == payload.module_id).
                "module_id": module_id,
                "state_key": key,
                "state_value": value,
                "system_generated": true,
            }),
            privacy_flag: false,
            privacy_mode: citizen_types::PrivacyMode::None,
            payload_commitment: None,
            ciphertext_hex: None,
            nonce_hex: None,
            salt_hex: None,
            kdf_params: None,
            consent_receipt: None,
            authorized_readers: vec![],
            custodian_policy_id: None,
            field_reader_acls: BTreeMap::new(),
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            author: format!("system.execution#{module_id}"),
            signature: commitment,
            timestamp: chrono::Utc::now().timestamp(),
        };
        self.storage
            .store_entry(entry)
            .map_err(|e| ExecutionError::HostError(e.to_string()))
    }

    fn load_state(
        &self,
        module_id: &str,
        key: &str,
    ) -> std::result::Result<Option<String>, ExecutionError> {
        let entries = self
            .storage
            .namespace_entries(&"execution.module".to_string())
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;

        // Latest write = max (timestamp, entry_id); entry ids are v7 for
        // host-written state so same-second writes still order chronologically.
        let latest = entries
            .iter()
            .filter(|e| e.object_id == module_id && e.action == "STATE_WRITE")
            .filter(|e| {
                e.payload.get("state_key").and_then(|v| v.as_str()) == Some(key)
            })
            .max_by_key(|e| (e.timestamp, e.entry_id));
        Ok(latest.and_then(|e| {
            e.payload.get("state_value").and_then(|v| v.as_str()).map(String::from)
        }))
    }

    fn verify_signature_batch(
        &self,
        batch_json: &str,
    ) -> std::result::Result<u32, ExecutionError> {
        const MAX_BATCH_JSON: usize = 1_048_576; // 1 MB
        const MAX_BATCH_ITEMS: usize = 256;

        if batch_json.len() > MAX_BATCH_JSON {
            return Err(ExecutionError::SecurityViolation(format!(
                "batch JSON exceeds size limit: {} bytes (max {})",
                batch_json.len(),
                MAX_BATCH_JSON
            )));
        }

        let items: Vec<serde_json::Value> =
            serde_json::from_str(batch_json).map_err(|e| {
                ExecutionError::HostError(format!("invalid batch JSON: {e}"))
            })?;

        if items.len() > MAX_BATCH_ITEMS {
            return Err(ExecutionError::SecurityViolation(format!(
                "batch exceeds item limit: {} items (max {})",
                items.len(),
                MAX_BATCH_ITEMS
            )));
        }

        let mut valid = 0u32;
        for item in &items {
            let did = item.get("signer_did").and_then(|v| v.as_str()).unwrap_or("");
            let msg = item.get("message_hex").and_then(|v| v.as_str()).unwrap_or("");
            let sig = item.get("signature_hex").and_then(|v| v.as_str()).unwrap_or("");
            if let Ok(true) = self.verify_signature(did, msg, sig) {
                valid += 1;
            }
        }
        Ok(valid)
    }

    fn call_module(
        &self,
        target_module_id: &str,
        params_json: &str,
    ) -> std::result::Result<Option<String>, ExecutionError> {
        if self.call_depth >= self.max_call_depth {
            return Err(ExecutionError::SecurityViolation(format!(
                "cross-contract call depth exceeded: {}/{}",
                self.call_depth, self.max_call_depth
            )));
        }

        let engine = self.engine.as_ref().ok_or_else(|| {
            ExecutionError::HostError("execution engine not available for cross-contract call".into())
        })?;

        // Check target module is activated
        let entries = self
            .storage
            .namespace_entries(&"execution.module".to_string())
            .map_err(|e| ExecutionError::HostError(e.to_string()))?;
        let activated = entries.iter().any(|e| {
            e.object_id == target_module_id && e.action == "ACTIVATE_MODULE"
        });
        if !activated {
            return Err(ExecutionError::AccessDenied(format!(
                "target module '{target_module_id}' is not activated"
            )));
        }

        let wasm_bytes = self.load_module_bytecode(target_module_id)?;

        let callee_host = LedgerWasmHost {
            storage: self.storage.clone(),
            engine: self.engine.clone(),
            call_depth: self.call_depth + 1,
            max_call_depth: self.max_call_depth,
            cross_call_gas_limit: self.cross_call_gas_limit,
            module_id: Some(target_module_id.to_string()),
        };

        let result = engine.execute(
            &wasm_bytes,
            target_module_id,
            params_json,
            self.cross_call_gas_limit,
            Arc::new(callee_host),
        )?;

        Ok(result
            .return_value
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }
}

impl<S: LedgerStorage + 'static> Ledger<S> {
    /// Execute a WASM module that has been registered and activated in the
    /// `execution.module` namespace.
    ///
    /// Looks up the module's bytecode from the REGISTER_MODULE entry, checks
    /// that an ACTIVATE_MODULE entry exists, and runs the handler.
    pub fn execute_wasm_module(
        &self,
        module_id: &str,
        params_json: &str,
        gas_limit: u64,
    ) -> Result<ExecutionResult> {
        let engine = self.wasm_engine.as_ref().ok_or_else(|| {
            ProtocolError::ValidationFailed("wasm execution not enabled on this ledger".into())
        })?;

        // Verify the module is activated
        let entries = self
            .storage
            .namespace_entries(&"execution.module".to_string())?;
        let activated = entries.iter().any(|e| {
            e.object_id == module_id && e.action == "ACTIVATE_MODULE"
        });
        if !activated {
            return Err(ProtocolError::ValidationFailed(format!(
                "module '{module_id}' is not activated"
            )));
        }

        let host = Arc::new(LedgerWasmHost {
            storage: self.storage.clone(),
            engine: Some(engine.clone()),
            call_depth: 0,
            max_call_depth: self
                .wasm_engine
                .as_ref()
                .map(|e| {
                    let cfg = ExecutionConfig::default();
                    let _ = e;
                    cfg.max_call_depth
                })
                .unwrap_or(4),
            cross_call_gas_limit: ExecutionConfig::default().cross_call_gas_limit,
            module_id: Some(module_id.to_string()),
        });

        let wasm_bytes = host
            .load_module_bytecode(module_id)
            .map_err(|e| ProtocolError::ValidationFailed(format!("load module: {e}")))?;

        engine
            .execute(&wasm_bytes, module_id, params_json, gas_limit, host)
            .map_err(|e| ProtocolError::ValidationFailed(format!("wasm execution: {e}")))
    }
}

impl Ledger<MemoryStorage> {
    pub fn in_memory() -> Self {
        Self::new(Arc::new(MemoryStorage::new()), KeyRegistry::new())
    }
}

#[cfg(test)]
mod tests {
    use super::{Ledger, GOVERNANCE_VOTE_NAMESPACE};
    use crate::canonical_json;
    use citizen_crypto::{
        entry_signing_message, governance_vote_message, hash_block_header, sign_message,
        verifying_key_to_string, ValidatorKeypair, ENTRY_SIGNING_DOMAIN_V2,
    };
    use citizen_pqsign::{
        checkpoint_anchor_message, sign_hybrid, HybridSigningKey, SLH_DSA_SIGNING_DOMAIN,
    };
    use citizen_execution::WasmHost;
    use citizen_storage::{LedgerStorage, MemoryStorage};
    use citizen_types::{
        Block, BlockHeader, CommitProof, EpochState, GovernanceVote, LedgerEntry,
        NamespaceDescriptor, NamespaceRule, NamespaceRuleset, PrivacyMode, ValidatorMetadata,
        ValidatorPerformance, ValidatorSetSnapshot, ValidatorStatus, VoteChoice,
    };
    use citizen_wallet::{sign_entry, EntryDraft, WalletKeypair};
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::Arc;
    use uuid::Uuid;

    fn test_entry(namespace: &str) -> LedgerEntry {
        LedgerEntry {
            entry_id: Uuid::new_v4(),
            namespace: namespace.to_string(),
            action: "RECORD_EVENT".into(),
            object_id: "LOT-239-A".into(),
            payload: json!({"from":"did:a","to":"did:b"}),
            privacy_flag: false,
            privacy_mode: PrivacyMode::None,
            payload_commitment: None,
            ciphertext_hex: None,
            nonce_hex: None,
            salt_hex: None,
            kdf_params: None,
            consent_receipt: None,
            authorized_readers: vec![],
            custodian_policy_id: None,
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            field_reader_acls: Default::default(),
            author: "did:a".into(),
            signature: "sig".into(),
            timestamp: 1_736_500_000,
        }
    }

    fn namespace_with_rules(name: &str, rules: Vec<NamespaceRule>) -> NamespaceRuleset {
        NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: name.to_string(),
                version: 1,
                rules_hash: "rules-v1".into(),
                governed_by: "governance".into(),
            },
            writers: BTreeSet::new(),
            validators: rules,
        }
    }

    fn grant_approver_keys(approvers: &[&str]) -> HashMap<String, ValidatorKeypair> {
        approvers
            .iter()
            .map(|approver| {
                (
                    (*approver).to_string(),
                    ValidatorKeypair::generate((*approver).to_string()),
                )
            })
            .collect()
    }

    fn grant_approvers_config(keys: &HashMap<String, ValidatorKeypair>) -> Vec<serde_json::Value> {
        let mut approver_ids: Vec<&String> = keys.keys().collect();
        approver_ids.sort();
        approver_ids
            .iter()
            .map(|approver| {
                let keypair = keys
                    .get(*approver)
                    .expect("grant approver keypair must exist");
                json!({
                    "id": approver,
                    "public_key": verifying_key_to_string(keypair.verifying_key())
                })
            })
            .collect()
    }

    fn attach_multisig_proofs(
        entry: &mut LedgerEntry,
        approvers: &[&str],
        keys: &HashMap<String, ValidatorKeypair>,
    ) {
        let amount = entry
            .payload
            .get("amount")
            .and_then(serde_json::Value::as_u64)
            .expect("multisig grant amount");

        let proofs: Vec<serde_json::Value> = approvers
            .iter()
            .map(|approver| {
                let keypair = keys
                    .get(*approver)
                    .expect("missing key for requested approver");
                let message = serde_json::to_string(&json!({
                    "entry_id": entry.entry_id,
                    "namespace": entry.namespace,
                    "action": entry.action,
                    "object_id": entry.object_id,
                    "author": entry.author,
                    "amount": amount,
                    "timestamp": entry.timestamp,
                    "approver": approver
                }))
                .expect("serialize signing message");
                let signature = sign_message(&keypair, message.as_bytes());
                json!({
                    "approver": approver,
                    "public_key": verifying_key_to_string(keypair.verifying_key()),
                    "signature": hex::encode(signature.to_bytes())
                })
            })
            .collect();

        entry.payload = json!({"amount": amount, "multisig_proofs": proofs});
    }

    fn envelope_multisig_payload(scope: &str, signers: serde_json::Value) -> serde_json::Value {
        json!({
            "envelope_multisig": {
                "signature_scope": scope,
                "signers": signers
            }
        })
    }

    #[test]
    fn supports_generic_field_uniqueness_on_payload() {
        let ledger = Ledger::in_memory();
        let namespace = "registry.land";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "unique_by_field".into(),
                config: json!({"field_path":"payload.to"}),
            }],
        )]);

        let first = test_entry(namespace);
        let second = test_entry(namespace);

        ledger.apply_entry(first).expect("first entry should store");
        let err = ledger
            .apply_block(citizen_types::Block {
                header: citizen_types::BlockHeader {
                    height: 0,
                    prev_hash: "genesis".into(),
                    entry_root: "root".into(),
                    proposer: "validator-a".into(),
                    timestamp: 1_736_500_001,
                    commit_proof: CommitProof {
                        aggregated_signature: "".into(),
                        participant_ids: BTreeSet::new(),
                        proof_scheme: None,
                    },
                },
                entries: vec![second],
            })
            .expect_err("duplicate payload.to must fail");

        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    fn rejects_submission_older_than_chain_genesis() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![namespace_with_rules("registry.land", vec![])]);
        ledger
            .storage()
            .store_block(citizen_types::Block {
                header: citizen_types::BlockHeader {
                    height: 0,
                    prev_hash: "genesis".into(),
                    entry_root: "root".into(),
                    proposer: "greenarmor".into(),
                    timestamp: 1_736_600_000,
                    commit_proof: CommitProof {
                        aggregated_signature: String::new(),
                        participant_ids: BTreeSet::new(),
                        proof_scheme: None,
                    },
                },
                entries: vec![],
            })
            .expect("genesis stores");

        let mut stale = test_entry("registry.land");
        stale.timestamp = 1_736_500_000;

        let err = ledger
            .validate_entry_submission(&stale)
            .expect_err("entry older than genesis must be rejected");
        assert!(
            err.to_string().contains("precedes chain genesis"),
            "unexpected error: {err}"
        );

        let mut fresh = test_entry("registry.land");
        fresh.timestamp = 1_736_600_100;
        ledger
            .validate_entry_submission(&fresh)
            .expect("entry after genesis is accepted");
    }

    #[test]
    fn supports_custom_business_rule_handlers() {
        let ledger = Ledger::in_memory();
        let namespace = "business.custom";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_region".into(),
                config: json!({"allowed":["eu-west"]}),
            }],
        )]);
        ledger.register_rule_handler("require_region", |_, entry, config| {
            let allowed = config
                .get("allowed")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    citizen_types::ProtocolError::ValidationFailed(
                        "require_region expects {allowed:[..]}".into(),
                    )
                })?;
            let entry_region = entry
                .payload
                .get("region")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    citizen_types::ProtocolError::ValidationFailed("region is required".into())
                })?;
            if allowed.iter().any(|v| v.as_str() == Some(entry_region)) {
                Ok(())
            } else {
                Err(citizen_types::ProtocolError::ValidationFailed(
                    "region not allowed".into(),
                ))
            }
        });

        let mut entry = test_entry(namespace);
        entry.payload = json!({"region":"eu-west"});

        ledger
            .apply_block(citizen_types::Block {
                header: citizen_types::BlockHeader {
                    height: 0,
                    prev_hash: "genesis".into(),
                    entry_root: "root".into(),
                    proposer: "validator-a".into(),
                    timestamp: 1_736_500_001,
                    commit_proof: CommitProof {
                        aggregated_signature: "".into(),
                        participant_ids: BTreeSet::new(),
                        proof_scheme: None,
                    },
                },
                entries: vec![entry],
            })
            .expect("custom rule should pass");
    }

    #[test]
    fn enforces_identity_allowed_actions() {
        let ledger = Ledger::in_memory();
        let namespace = "identity.citizen";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "allowed_actions".into(),
                config: json!({"actions":["REGISTER_IDENTITY","UPDATE_CLAIM","REVOKE_IDENTITY"]}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.action = "INVALID_ACTION".into();
        let err = ledger
            .apply_entry(entry)
            .expect_err("invalid action must fail");
        assert!(err.to_string().contains("is not allowed"));
    }

    #[test]
    fn enforces_author_matches_object_id_rule() {
        let ledger = Ledger::in_memory();
        let namespace = "identity.citizen";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "author_matches_object_id".into(),
                config: json!({}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.object_id = "did:ledger:alice".into();
        entry.author = "did:ledger:bob".into();
        let err = ledger
            .apply_entry(entry)
            .expect_err("identity subject mismatch must fail");
        assert!(err.to_string().contains("must match object_id"));
    }

    #[test]
    fn rejects_encrypted_entries_when_namespace_disallows_privacy() {
        let ledger = Ledger::in_memory();
        let namespace = "registry.land";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "privacy_policy".into(),
                config: json!({"allow_encryption":false}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.privacy_flag = true;
        entry.privacy_mode = PrivacyMode::Passphrase;
        entry.payload_commitment = Some("deadbeef".into());
        entry.ciphertext_hex = Some("00".into());
        entry.nonce_hex = Some("00".into());
        entry.salt_hex = Some("00".into());
        entry.kdf_params = Some(citizen_types::KdfParams {
            memory_kib: 19456,
            iterations: 2,
            parallelism: 1,
            output_length: 32,
        });
        entry.consent_receipt = Some(citizen_types::ConsentReceipt {
            subject_did: entry.author.clone(),
            data_hash: "deadbeef".into(),
            policy_ref: "policy:v1".into(),
            granted_at: entry.timestamp,
            expires_at: entry.timestamp + 100,
            authorized_readers: vec![],
            custodian_policy_id: None,
            field_reader_acls: Default::default(),
        });

        let err = ledger
            .apply_entry(entry)
            .expect_err("privacy disabled namespace must reject encrypted entries");
        assert!(err
            .to_string()
            .contains("does not permit encrypted payloads"));
    }

    #[test]
    fn requires_commitment_and_consent_for_encrypted_entries() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "privacy_policy".into(),
                config: json!({"allow_encryption":true}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.privacy_flag = true;
        entry.privacy_mode = PrivacyMode::Passphrase;
        let err = ledger
            .apply_entry(entry)
            .expect_err("missing encrypted metadata must fail");
        assert!(err
            .to_string()
            .contains("must include ciphertext, nonce, and payload_commitment"));
    }

    #[test]
    fn accepts_wallet_signed_encrypt_then_commit_entry_when_namespace_allows_privacy() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "privacy_policy".into(),
                config: json!({"allow_encryption": true}),
            }],
        )]);

        let keypair = WalletKeypair::generate();
        let draft = EntryDraft {
            namespace: namespace.to_string(),
            action: "RECORD_EVENT".to_string(),
            object_id: "AUD-ETC-1".to_string(),
            payload: json!({"event":"BID_OPENED","document_hash":"abc123"}),
            privacy_flag: true,
            privacy_mode: PrivacyMode::Passphrase,
            encryption_passphrase: Some("e2e-opt-in-passphrase".to_string()),
            authorized_readers: vec![],
            custodian_policy_id: None,
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            field_reader_acls: Default::default(),
            reader_public_keys: Default::default(),
            author: "did:ledger:auditor".to_string(),
            timestamp: 1_736_500_222,
        };

        let entry = sign_entry(draft, &keypair).expect("wallet should sign encrypted entry");
        ledger
            .apply_entry(entry)
            .expect("ledger should accept valid encrypt-then-commit entry");
    }

    #[test]
    fn accepts_wallet_signed_selective_encryption_entry_when_namespace_allows_privacy() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "privacy_policy".into(),
                config: json!({"allow_encryption": true}),
            }],
        )]);

        let keypair = WalletKeypair::generate();
        let draft = EntryDraft {
            namespace: namespace.to_string(),
            action: "RECORD_EVENT".to_string(),
            object_id: "AUD-ETC-SELECTIVE-1".to_string(),
            payload: json!({
                "public_fields": {"event":"BID_OPENED","document_hash":"abc123"},
                "private_fields": {"vendor_email":"alice@example.org","amount":9000},
                "public_allowlist": ["document_hash","event"]
            }),
            privacy_flag: true,
            privacy_mode: PrivacyMode::Passphrase,
            encryption_passphrase: Some("e2e-opt-in-passphrase".to_string()),
            authorized_readers: vec![],
            custodian_policy_id: None,
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            field_reader_acls: Default::default(),
            reader_public_keys: Default::default(),
            author: "did:ledger:auditor".to_string(),
            timestamp: 1_736_500_223,
        };

        let entry = sign_entry(draft, &keypair).expect("wallet should sign selective entry");
        ledger
            .apply_entry(entry)
            .expect("ledger should accept valid selective encrypted entry");
    }

    #[test]
    fn rejects_selective_encryption_entry_with_mismatched_allowlist() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "privacy_policy".into(),
                config: json!({"allow_encryption": true}),
            }],
        )]);

        let keypair = WalletKeypair::generate();
        let draft = EntryDraft {
            namespace: namespace.to_string(),
            action: "RECORD_EVENT".to_string(),
            object_id: "AUD-ETC-SELECTIVE-2".to_string(),
            payload: json!({
                "public_fields": {"event":"BID_OPENED"},
                "private_fields": {"vendor_email":"alice@example.org"},
                "public_allowlist": ["event"]
            }),
            privacy_flag: true,
            privacy_mode: PrivacyMode::Passphrase,
            encryption_passphrase: Some("e2e-opt-in-passphrase".to_string()),
            authorized_readers: vec![],
            custodian_policy_id: None,
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            field_reader_acls: Default::default(),
            reader_public_keys: Default::default(),
            author: "did:ledger:auditor".to_string(),
            timestamp: 1_736_500_224,
        };

        let mut entry = sign_entry(draft, &keypair).expect("wallet should sign selective entry");
        entry.payload["public_allowlist"] = json!(["event", "extra"]);
        let err = ledger
            .apply_entry(entry)
            .expect_err("ledger should reject malformed selective entry");
        assert!(err
            .to_string()
            .contains("must exactly match payload.public_fields keys"));
    }

    #[test]
    fn enforces_consent_policy_ttl_checks() {
        let ledger = Ledger::in_memory();
        let namespace = "consent.receipt";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "consent_policy".into(),
                config: json!({
                    "required_fields":["data_hash", "policy_ref", "expires_at"],
                    "max_ttl_secs": 3_600
                }),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = json!({
            "data_hash":"0xabc",
            "policy_ref":"policy:v1",
            "expires_at": entry.timestamp + 7_200
        });
        let err = ledger
            .apply_entry(entry)
            .expect_err("ttl above max must fail");
        assert!(err.to_string().contains("exceeds allowed"));
    }

    #[test]
    fn enforces_builder_credit_non_transferability_and_balance() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "max_daily_spend": 100,
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys)
                }),
            }],
        )]);

        let mut grant = test_entry(namespace);
        grant.action = "MULTISIG_CREDIT_GRANT".into();
        grant.object_id = "builder:alpha".into();
        grant.author = "governance:ops".into();
        grant.payload = json!({"amount": 50_u64});
        let grant_id = grant.entry_id.to_string();
        attach_multisig_proofs(
            &mut grant,
            &["grant:ops-1", "grant:ops-2", "grant:ops-3"],
            &grant_keys,
        );
        ledger.apply_entry(grant).expect("grant should pass");

        let mut spend = test_entry(namespace);
        spend.action = "SPONSOR_USAGE".into();
        spend.object_id = "builder:alpha".into();
        spend.author = "builder:alpha".into();
        spend.payload = json!({
            "amount": 40_u64,
            "credit_grant_id": grant_id,
            "sponsorship_id":"spn-1",
            "sponsored_did":"did:ledger:user1"
        });
        ledger.apply_entry(spend).expect("spend should pass");

        let mut transfer = test_entry(namespace);
        transfer.action = "TRANSFER_CREDITS".into();
        transfer.object_id = "builder:alpha".into();
        transfer.author = "builder:alpha".into();
        transfer.payload = json!({"amount": 1_u64, "to_builder":"builder:beta"});
        let transfer_err = ledger
            .apply_entry(transfer)
            .expect_err("transfers should be rejected");
        assert!(transfer_err.to_string().contains("non-transferable"));

        let mut over_spend = test_entry(namespace);
        over_spend.action = "SPONSOR_USAGE".into();
        over_spend.object_id = "builder:alpha".into();
        over_spend.author = "builder:alpha".into();
        over_spend.payload = json!({
            "amount": 20_u64,
            "credit_grant_id": grant_id,
            "sponsorship_id":"spn-2",
            "sponsored_did":"did:ledger:user2"
        });
        let balance_err = ledger
            .apply_entry(over_spend)
            .expect_err("overspend should fail");
        assert!(balance_err
            .to_string()
            .contains("insufficient builder credits"));
    }

    #[test]
    fn enforces_builder_sponsorship_daily_limit_and_unique_sponsorship_id() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "max_daily_spend": 25,
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys)
                }),
            }],
        )]);

        let mut grant = test_entry(namespace);
        grant.action = "MULTISIG_CREDIT_GRANT".into();
        grant.object_id = "builder:alpha".into();
        grant.author = "governance:ops".into();
        grant.payload = json!({"amount": 100_u64});
        let grant_id = grant.entry_id.to_string();
        attach_multisig_proofs(
            &mut grant,
            &["grant:ops-1", "grant:ops-2", "grant:ops-3"],
            &grant_keys,
        );
        ledger.apply_entry(grant).expect("grant should pass");

        let mut spend = test_entry(namespace);
        spend.action = "SPONSOR_USAGE".into();
        spend.object_id = "builder:alpha".into();
        spend.author = "builder:alpha".into();
        spend.payload = json!({
            "amount": 10_u64,
            "credit_grant_id": grant_id,
            "sponsorship_id":"dup-id",
            "sponsored_did":"did:ledger:user1"
        });
        ledger
            .apply_entry(spend.clone())
            .expect("first spend should pass");

        let duplicate_err = ledger
            .apply_entry(spend)
            .expect_err("duplicate sponsorship_id should fail");
        assert!(duplicate_err.to_string().contains("already been used"));

        let mut limit_breach = test_entry(namespace);
        limit_breach.action = "SPONSOR_USAGE".into();
        limit_breach.object_id = "builder:alpha".into();
        limit_breach.author = "builder:alpha".into();
        limit_breach.payload = json!({
            "amount": 20_u64,
            "credit_grant_id": grant_id,
            "sponsorship_id":"spn-3",
            "sponsored_did":"did:ledger:user3"
        });
        let limit_err = ledger
            .apply_entry(limit_breach)
            .expect_err("daily max spend should fail");
        assert!(limit_err
            .to_string()
            .contains("daily sponsored spend limit exceeded"));
    }

    #[test]
    fn enforces_credit_grant_linkage_for_sponsored_usage() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys)
                }),
            }],
        )]);

        let mut grant = test_entry(namespace);
        grant.action = "MULTISIG_CREDIT_GRANT".into();
        grant.object_id = "builder:alpha".into();
        grant.author = "governance:ops".into();
        grant.payload = json!({"amount": 50_u64});
        let grant_id = grant.entry_id.to_string();
        attach_multisig_proofs(
            &mut grant,
            &["grant:ops-1", "grant:ops-2", "grant:ops-3"],
            &grant_keys,
        );
        ledger.apply_entry(grant).expect("grant should pass");

        let mut missing_grant_link = test_entry(namespace);
        missing_grant_link.action = "SPONSOR_USAGE".into();
        missing_grant_link.object_id = "builder:alpha".into();
        missing_grant_link.author = "builder:alpha".into();
        missing_grant_link.payload = json!({"amount": 1_u64, "sponsorship_id":"spn-no-grant", "sponsored_did":"did:ledger:user1"});
        let missing_err = ledger
            .apply_entry(missing_grant_link)
            .expect_err("sponsor usage should require credit_grant_id");
        assert!(missing_err.to_string().contains("payload.credit_grant_id"));

        let mut unknown_grant_link = test_entry(namespace);
        unknown_grant_link.action = "SPONSOR_USAGE".into();
        unknown_grant_link.object_id = "builder:alpha".into();
        unknown_grant_link.author = "builder:alpha".into();
        unknown_grant_link.payload = json!({
            "amount": 1_u64,
            "credit_grant_id": "not-a-real-grant",
            "sponsorship_id":"spn-unknown-grant",
            "sponsored_did":"did:ledger:user2"
        });
        let unknown_err = ledger
            .apply_entry(unknown_grant_link)
            .expect_err("unknown credit_grant_id should fail");
        assert!(unknown_err
            .to_string()
            .contains("does not reference an active builder grant"));

        let mut valid = test_entry(namespace);
        valid.action = "SPONSOR_USAGE".into();
        valid.object_id = "builder:alpha".into();
        valid.author = "builder:alpha".into();
        valid.payload = json!({
            "amount": 1_u64,
            "credit_grant_id": grant_id,
            "sponsorship_id":"spn-valid-grant",
            "sponsored_did":"did:ledger:user3"
        });
        ledger
            .apply_entry(valid)
            .expect("known credit_grant_id should pass");
    }

    #[test]
    fn enforces_multisig_credit_grant_threshold_and_approver_allowlist() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys)
                }),
            }],
        )]);

        let mut legacy_grant = test_entry(namespace);
        legacy_grant.action = "CREDIT_GRANT".into();
        legacy_grant.object_id = "builder:alpha".into();
        legacy_grant.author = "governance:ops".into();
        legacy_grant.payload = json!({"amount": 25_u64});
        let legacy_err = ledger
            .apply_entry(legacy_grant)
            .expect_err("legacy opcode should be rejected");
        assert!(legacy_err
            .to_string()
            .contains("must use MULTISIG_CREDIT_GRANT"));

        let mut insufficient = test_entry(namespace);
        insufficient.action = "MULTISIG_CREDIT_GRANT".into();
        insufficient.object_id = "builder:alpha".into();
        insufficient.author = "governance:ops".into();
        insufficient.payload = json!({"amount": 25_u64});
        attach_multisig_proofs(
            &mut insufficient,
            &["grant:ops-1", "grant:ops-2"],
            &grant_keys,
        );
        let insufficient_err = ledger
            .apply_entry(insufficient)
            .expect_err("insufficient approvals should fail");
        assert!(insufficient_err
            .to_string()
            .contains("requires at least 3 unique approvals"));

        let mut unauthorized = test_entry(namespace);
        unauthorized.action = "MULTISIG_CREDIT_GRANT".into();
        unauthorized.object_id = "builder:alpha".into();
        unauthorized.author = "governance:ops".into();
        unauthorized.payload = json!({"amount": 25_u64});
        attach_multisig_proofs(
            &mut unauthorized,
            &["grant:ops-1", "grant:ops-2", "grant:ops-3"],
            &grant_keys,
        );
        unauthorized.payload["multisig_proofs"][2]["approver"] = json!("grant:rogue");
        let unauthorized_err = ledger
            .apply_entry(unauthorized)
            .expect_err("unauthorized approver should fail");
        assert!(unauthorized_err
            .to_string()
            .contains("outside grant_approvers"));
    }

    #[test]
    fn programmable_multisig_grant_allows_automation_after_policy_setup() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys),
                    "programmable_multisig": {
                        "enabled": true,
                        "policy_id": "builder-auto-v1",
                        "actors": ["automation.builder-credit-bot"],
                        "max_grant_amount": 75
                    }
                }),
            }],
        )]);

        let mut grant = test_entry(namespace);
        grant.action = "PROGRAMMABLE_CREDIT_GRANT".into();
        grant.object_id = "builder:alpha".into();
        grant.author = "automation.builder-credit-bot".into();
        grant.payload = json!({"amount": 40_u64, "policy_id": "builder-auto-v1"});
        let grant_id = grant.entry_id.to_string();
        ledger.apply_entry(grant).expect(
            "programmable grant should pass without manual signatures once policy is configured",
        );

        let mut spend = test_entry(namespace);
        spend.action = "SPONSOR_USAGE".into();
        spend.object_id = "builder:alpha".into();
        spend.author = "builder:alpha".into();
        spend.payload = json!({"amount": 30_u64, "credit_grant_id": grant_id, "sponsorship_id":"prog-spn-1", "sponsored_did":"did:ledger:user1"});
        ledger
            .apply_entry(spend)
            .expect("spend should use programmable granted balance");
    }

    #[test]
    fn programmable_multisig_grant_enforces_actor_and_amount_limits() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys),
                    "programmable_multisig": {
                        "enabled": true,
                        "policy_id": "builder-auto-v1",
                        "actors": ["automation.builder-credit-bot"],
                        "max_grant_amount": 50
                    }
                }),
            }],
        )]);

        let mut unauthorized_actor = test_entry(namespace);
        unauthorized_actor.action = "PROGRAMMABLE_CREDIT_GRANT".into();
        unauthorized_actor.object_id = "builder:alpha".into();
        unauthorized_actor.author = "automation.rogue".into();
        unauthorized_actor.payload = json!({"amount": 40_u64, "policy_id": "builder-auto-v1"});
        let actor_err = ledger
            .apply_entry(unauthorized_actor)
            .expect_err("unapproved automation actor must fail");
        assert!(actor_err
            .to_string()
            .contains("not an approved automation actor"));

        let mut over_cap = test_entry(namespace);
        over_cap.action = "PROGRAMMABLE_CREDIT_GRANT".into();
        over_cap.object_id = "builder:alpha".into();
        over_cap.author = "automation.builder-credit-bot".into();
        over_cap.payload = json!({"amount": 60_u64, "policy_id": "builder-auto-v1"});
        let amount_err = ledger
            .apply_entry(over_cap)
            .expect_err("amount above max_grant_amount should fail");
        assert!(amount_err.to_string().contains("max_grant_amount"));
    }

    #[test]
    fn rejects_multisig_grant_when_proof_key_does_not_match_configured_approver_key() {
        let ledger = Ledger::in_memory();
        let namespace = "builder.credits";
        let grant_keys = grant_approver_keys(&[
            "grant:ops-1",
            "grant:ops-2",
            "grant:ops-3",
            "grant:ops-4",
            "grant:ops-5",
        ]);
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "builder_credit_policy".into(),
                config: json!({
                    "required_grant_approvals": 3,
                    "grant_approvers": grant_approvers_config(&grant_keys)
                }),
            }],
        )]);

        let mut grant = test_entry(namespace);
        grant.action = "MULTISIG_CREDIT_GRANT".into();
        grant.object_id = "builder:alpha".into();
        grant.author = "governance:ops".into();
        grant.payload = json!({"amount": 25_u64});
        attach_multisig_proofs(
            &mut grant,
            &["grant:ops-1", "grant:ops-2", "grant:ops-3"],
            &grant_keys,
        );

        let mismatched_key = verifying_key_to_string(
            ValidatorKeypair::generate("grant:rogue".into()).verifying_key(),
        );
        grant.payload["multisig_proofs"][0]["public_key"] = json!(mismatched_key);

        let err = ledger
            .apply_entry(grant)
            .expect_err("mismatched proof key should fail");
        assert!(err
            .to_string()
            .contains("public_key does not match configured key"));
    }

    #[test]
    fn enforces_asset_trustline_capacity_release_and_clawback_controls() {
        let ledger = Ledger::in_memory();
        let namespace = "asset.control";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "asset_control_policy".into(),
                config: json!({"allowed_policy_flags": ["kyc_required", "attestation_required", "clawback_enabled"]}),
            }],
        )]);

        let mut trustline = test_entry(namespace);
        trustline.action = "TRUSTLINE_OPEN".into();
        trustline.object_id = "did:ledger:alice".into();
        trustline.author = "did:ledger:alice".into();
        trustline.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "max_holding": 100_u64,
            "policy_flags": ["kyc_required"],
            "disclosure": {"mode":"hashed", "commitment":"0xabc"}
        });
        ledger
            .apply_entry(trustline)
            .expect("trustline should pass");

        let mut hold = test_entry(namespace);
        hold.action = "ASSET_HOLD".into();
        hold.object_id = "did:ledger:alice".into();
        hold.author = "issuer:treasury".into();
        hold.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 80_u64,
            "policy_flags": ["kyc_required"],
            "disclosure": {"mode":"public"}
        });
        ledger.apply_entry(hold).expect("hold should pass");

        let mut over_cap = test_entry(namespace);
        over_cap.action = "ASSET_HOLD".into();
        over_cap.object_id = "did:ledger:alice".into();
        over_cap.author = "issuer:treasury".into();
        over_cap.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 30_u64,
            "policy_flags": ["kyc_required"],
            "disclosure": {"mode":"public"}
        });
        let cap_err = ledger
            .apply_entry(over_cap)
            .expect_err("holding above trustline cap should fail");
        assert!(cap_err.to_string().contains("trustline capacity exceeded"));

        let mut release = test_entry(namespace);
        release.action = "ASSET_RELEASE".into();
        release.object_id = "did:ledger:alice".into();
        release.author = "did:ledger:alice".into();
        release.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 20_u64,
            "policy_flags": ["kyc_required"],
            "disclosure": {"mode":"public"}
        });
        ledger.apply_entry(release).expect("release should pass");

        let mut invalid_flag = test_entry(namespace);
        invalid_flag.action = "ASSET_HOLD".into();
        invalid_flag.object_id = "did:ledger:alice".into();
        invalid_flag.author = "issuer:treasury".into();
        invalid_flag.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 5_u64,
            "policy_flags": ["unaudited_flag"],
            "disclosure": {"mode":"public"}
        });
        let flag_err = ledger
            .apply_entry(invalid_flag)
            .expect_err("unknown policy flags should be rejected");
        assert!(flag_err
            .to_string()
            .contains("asset policy flag is not allowed"));

        let mut revoke_without_flag = test_entry(namespace);
        revoke_without_flag.action = "ASSET_REVOKE".into();
        revoke_without_flag.object_id = "did:ledger:alice".into();
        revoke_without_flag.author = "issuer:treasury".into();
        revoke_without_flag.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 5_u64,
            "policy_flags": ["kyc_required"],
            "disclosure": {"mode":"public"}
        });
        let revoke_without_flag_err = ledger
            .apply_entry(revoke_without_flag)
            .expect_err("revocation without clawback flag should fail");
        assert!(revoke_without_flag_err
            .to_string()
            .contains("clawback_enabled"));

        let mut clawback_trustline = test_entry(namespace);
        clawback_trustline.action = "TRUSTLINE_OPEN".into();
        clawback_trustline.object_id = "did:ledger:bob".into();
        clawback_trustline.author = "did:ledger:bob".into();
        clawback_trustline.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "max_holding": 100_u64,
            "policy_flags": ["kyc_required", "clawback_enabled"],
            "disclosure": {"mode":"public"}
        });
        ledger
            .apply_entry(clawback_trustline)
            .expect("clawback trustline should pass");

        let mut bob_hold = test_entry(namespace);
        bob_hold.action = "ASSET_HOLD".into();
        bob_hold.object_id = "did:ledger:bob".into();
        bob_hold.author = "issuer:treasury".into();
        bob_hold.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 30_u64,
            "policy_flags": ["kyc_required", "clawback_enabled"],
            "disclosure": {"mode":"public"}
        });
        ledger.apply_entry(bob_hold).expect("bob hold should pass");

        let mut revoke_with_flag = test_entry(namespace);
        revoke_with_flag.action = "ASSET_REVOKE".into();
        revoke_with_flag.object_id = "did:ledger:bob".into();
        revoke_with_flag.author = "issuer:treasury".into();
        revoke_with_flag.payload = json!({
            "issuer": "issuer:treasury",
            "asset_code": "CITZ-CRED",
            "amount": 10_u64,
            "policy_flags": ["kyc_required", "clawback_enabled"],
            "disclosure": {"mode":"public"}
        });
        ledger
            .apply_entry(revoke_with_flag)
            .expect("revocation with clawback flag should pass");
    }

    #[test]
    fn enforces_wasm_runtime_policy_requirements() {
        let ledger = Ledger::in_memory();
        let namespace = "execution.module";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "wasm_runtime_policy".into(),
                config: json!({
                    "allowed_module_classes": ["asset", "interop"],
                    "required_governance_approvals": 3
                }),
            }],
        )]);

        let mut register = test_entry(namespace);
        register.action = "REGISTER_MODULE".into();
        register.object_id = "module.asset.v1".into();
        register.payload = json!({
            "module_id": "module.asset.v1",
            "module_class": "asset",
            "wasm_hash": "wasm:abc",
            "audit_hash": "audit:abc",
            "wasm_bytes": "AAECAwQFBgc="
        });
        ledger
            .apply_entry(register)
            .expect("registered module should pass policy");

        let mut activate = test_entry(namespace);
        activate.action = "ACTIVATE_MODULE".into();
        activate.object_id = "module.asset.v1".into();
        activate.payload = json!({
            "module_id": "module.asset.v1",
            "governance_approvals": 2
        });

        let err = ledger
            .apply_entry(activate)
            .expect_err("activation below quorum should fail");
        assert!(err
            .to_string()
            .contains("governance approvals 2 below required 3"));
    }

    #[test]
    fn enforces_interop_adapter_policy_standard_allowlist() {
        let ledger = Ledger::in_memory();
        let namespace = "interop.adapter";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "interop_adapter_policy".into(),
                config: json!({"allowed_standards":["did-core","vc-data-model"]}),
            }],
        )]);

        let mut register = test_entry(namespace);
        register.action = "REGISTER_ADAPTER".into();
        register.object_id = "adapter.did.v1".into();
        register.payload = json!({
            "adapter_id":"adapter.did.v1",
            "standard":"did-core",
            "spec_ref":"https://www.w3.org/TR/did-core/"
        });
        ledger
            .apply_entry(register)
            .expect("did-core adapter should pass policy");

        let mut unsupported = test_entry(namespace);
        unsupported.action = "LINK_IDENTIFIER".into();
        unsupported.object_id = "did:ledger:alice".into();
        unsupported.payload = json!({
            "standard":"custom-oneoff",
            "remote_id":"did:web:example.com:alice"
        });
        let err = ledger
            .apply_entry(unsupported)
            .expect_err("unsupported standards must fail");
        assert!(err
            .to_string()
            .contains("interop standard 'custom-oneoff' is not governance approved"));
    }

    #[test]
    fn envelope_multisig_policy_passes_for_targeted_action() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "envelope_multisig_policy".into(),
                config: json!({
                    "actions": ["RECORD_EVENT"],
                    "allowed_signers": ["did:key:alice", "did:key:bob", "did:key:carol"],
                    "threshold": 2,
                    "signature_scope": "canonical_payload_v1",
                    "required_roles": ["initiator", "approver"]
                }),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = envelope_multisig_payload(
            "canonical_payload_v1",
            json!([
                {"id": "did:key:alice", "role": "initiator"},
                {"id": "did:key:bob", "role": "approver"}
            ]),
        );

        ledger
            .apply_entry(entry)
            .expect("targeted multisig policy should pass with valid signer set");
    }

    #[test]
    fn envelope_multisig_policy_rejects_threshold_shortfall() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "envelope_multisig_policy".into(),
                config: json!({
                    "allowed_signers": ["did:key:alice", "did:key:bob", "did:key:carol"],
                    "threshold": 3,
                    "signature_scope": "canonical_payload_v1"
                }),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = envelope_multisig_payload(
            "canonical_payload_v1",
            json!(["did:key:alice", "did:key:bob"]),
        );
        let err = ledger
            .apply_entry(entry)
            .expect_err("threshold shortfall should fail");
        assert!(err
            .to_string()
            .contains("must include at least 3 unique signers"));
    }

    #[test]
    fn envelope_multisig_policy_rejects_signer_allowlist_mismatch() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "envelope_multisig_policy".into(),
                config: json!({
                    "allowed_signers": ["did:key:alice", "did:key:bob"],
                    "threshold": 2,
                    "signature_scope": "canonical_payload_v1"
                }),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = envelope_multisig_payload(
            "canonical_payload_v1",
            json!(["did:key:alice", "did:key:mallory"]),
        );
        let err = ledger
            .apply_entry(entry)
            .expect_err("unauthorized signer should fail");
        assert!(err.to_string().contains("outside allowed_signers"));
    }

    #[test]
    fn envelope_multisig_policy_rejects_missing_required_role() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "envelope_multisig_policy".into(),
                config: json!({
                    "allowed_signers": ["did:key:alice", "did:key:bob"],
                    "threshold": 2,
                    "signature_scope": "canonical_payload_v1",
                    "required_roles": ["initiator", "approver"]
                }),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = envelope_multisig_payload(
            "canonical_payload_v1",
            json!([
                {"id": "did:key:alice", "role": "initiator"},
                {"id": "did:key:bob", "role": "observer"}
            ]),
        );
        let err = ledger
            .apply_entry(entry)
            .expect_err("required role mismatch should fail");
        assert!(err.to_string().contains("missing required role approver"));
    }

    #[test]
    fn envelope_multisig_policy_skips_non_targeted_action() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "envelope_multisig_policy".into(),
                config: json!({
                    "actions": ["MULTISIG_COMMIT"],
                    "allowed_signers": ["did:key:alice", "did:key:bob"],
                    "threshold": 2,
                    "signature_scope": "canonical_payload_v1"
                }),
            }],
        )]);

        let entry = test_entry(namespace);
        ledger
            .apply_entry(entry)
            .expect("non-targeted action should not require multisig payload");
    }
    #[test]
    fn validate_entry_submission_requires_verifiable_signature_material() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let entry = test_entry(namespace);
        let err = ledger
            .validate_entry_submission(&entry)
            .expect_err("submission without key material must fail");
        assert!(err
            .to_string()
            .contains("unable to resolve verifying key for submission"));
    }

    #[test]
    fn validate_entry_submission_accepts_valid_author_public_key_signature() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let keypair = ValidatorKeypair::generate("did:author:a".into());
        let mut entry = test_entry(namespace);
        entry.payload["author_public_key"] =
            json!(verifying_key_to_string(keypair.verifying_key()));
        let signing_payload = serde_json::json!({
            "entry_id": entry.entry_id,
            "namespace": entry.namespace,
            "action": entry.action,
            "object_id": entry.object_id,
            "payload": entry.payload,
            "author": entry.author,
            "timestamp": entry.timestamp,
        });
        let signature = sign_message(&keypair, canonical_json(&signing_payload).as_bytes());
        entry.signature = hex::encode(signature.to_bytes());

        ledger
            .validate_entry_submission(&entry)
            .expect("valid signature should be accepted");
    }

    fn hybrid_test_key() -> HybridSigningKey {
        HybridSigningKey::from_seeds(&"51".repeat(32), &"61".repeat(32)).expect("hybrid key")
    }

    fn sign_entry_hybrid(entry: &mut LedgerEntry, key: &HybridSigningKey, domain: &str) {
        entry.signature = sign_hybrid(key, domain, entry_signing_message(entry).as_bytes());
    }

    fn ed25519_signed_entry(namespace: &str) -> LedgerEntry {
        let keypair = ValidatorKeypair::generate("did:author:a".into());
        let mut entry = test_entry(namespace);
        entry.author = format!(
            "did:key:ed25519:{}",
            verifying_key_to_string(keypair.verifying_key())
        );
        let signing_payload = serde_json::json!({
            "entry_id": entry.entry_id,
            "namespace": entry.namespace,
            "action": entry.action,
            "object_id": entry.object_id,
            "payload": entry.payload,
            "author": entry.author,
            "timestamp": entry.timestamp,
        });
        let signature = sign_message(&keypair, canonical_json(&signing_payload).as_bytes());
        entry.signature = format!("ed25519:{}", hex::encode(signature.to_bytes()));
        entry
    }

    #[test]
    fn validate_entry_submission_accepts_hybrid_signature() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let key = hybrid_test_key();
        let mut entry = test_entry(namespace);
        entry.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut entry, &key, ENTRY_SIGNING_DOMAIN_V2);

        ledger
            .validate_entry_submission(&entry)
            .expect("hybrid signature should be accepted");
    }

    #[test]
    fn validate_entry_submission_rejects_hybrid_signature_with_wrong_domain() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let key = hybrid_test_key();
        let mut entry = test_entry(namespace);
        entry.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut entry, &key, "citizen.sig.v1");

        let err = ledger
            .validate_entry_submission(&entry)
            .expect_err("v1 domain signature must be rejected for entries");
        assert!(err
            .to_string()
            .contains("hybrid signature verification failed"));
    }

    #[test]
    fn validate_entry_submission_rejects_tampered_hybrid_entry() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let key = hybrid_test_key();
        let mut entry = test_entry(namespace);
        entry.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut entry, &key, ENTRY_SIGNING_DOMAIN_V2);
        entry.payload["to"] = json!("did:mallory");

        let err = ledger
            .validate_entry_submission(&entry)
            .expect_err("tampered hybrid entry must be rejected");
        assert!(err
            .to_string()
            .contains("hybrid signature verification failed"));
    }

    #[test]
    fn require_signature_scheme_enforces_configured_scheme() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature_scheme".into(),
                config: json!({"scheme": "hybrid-ed25519-mldsa65"}),
            }],
        )]);

        let ed25519_entry = ed25519_signed_entry(namespace);
        let err = ledger
            .validate_entry_submission(&ed25519_entry)
            .expect_err("ed25519 entry must fail a hybrid-required namespace");
        assert!(err
            .to_string()
            .contains("requires signature scheme 'hybrid-ed25519-mldsa65'"));

        let key = hybrid_test_key();
        let mut garbage_hybrid = test_entry(namespace);
        garbage_hybrid.author = key.verifying_key().to_did();
        garbage_hybrid.signature = format!(
            "hybrid-ed25519-mldsa65:{}",
            hex::encode(vec![0u8; 3373])
        );
        let err = ledger
            .validate_entry_submission(&garbage_hybrid)
            .expect_err("scheme rule must also trigger cryptographic verification");
        assert!(err
            .to_string()
            .contains("hybrid signature verification failed"));

        let mut entry = test_entry(namespace);
        entry.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut entry, &key, ENTRY_SIGNING_DOMAIN_V2);
        ledger
            .validate_entry_submission(&entry)
            .expect("hybrid entry satisfies the scheme rule");
    }

    #[test]
    fn require_signature_scheme_accepts_ed25519_when_configured() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature_scheme".into(),
                config: json!({"scheme": "ed25519"}),
            }],
        )]);

        ledger
            .validate_entry_submission(&ed25519_signed_entry(namespace))
            .expect("ed25519 entry satisfies the ed25519 scheme rule");
    }


    fn enforcement_ruleset(namespace: &str, version: u32, rules: Vec<NamespaceRule>) -> NamespaceRuleset {
        NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: namespace.to_string(),
                version,
                rules_hash: format!("rules-v{version}"),
                governed_by: "governance".into(),
            },
            writers: BTreeSet::new(),
            validators: rules,
        }
    }

    #[test]
    fn pq_enforcement_rollback_rehearsal() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";

        // Version 2 enforces hybrid signatures.
        ledger.bootstrap_namespaces(vec![enforcement_ruleset(
            namespace,
            2,
            vec![
                NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                NamespaceRule {
                    name: "require_signature_scheme".into(),
                    config: json!({"scheme": "hybrid-ed25519-mldsa65"}),
                },
            ],
        )]);

        let classical = ed25519_signed_entry(namespace);
        let err = ledger
            .validate_entry_submission(&classical)
            .expect_err("a classical writer must be blocked while the namespace is enforced");
        assert!(err
            .to_string()
            .contains("requires signature scheme 'hybrid-ed25519-mldsa65'"));

        let key = hybrid_test_key();
        let mut hybrid_entry = test_entry(namespace);
        hybrid_entry.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut hybrid_entry, &key, ENTRY_SIGNING_DOMAIN_V2);
        ledger
            .validate_entry_submission(&hybrid_entry)
            .expect("hybrid writers keep working while enforced");

        // Rolling back is a new ruleset version without the scheme rule.
        ledger.bootstrap_namespaces(vec![enforcement_ruleset(
            namespace,
            3,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);
        ledger
            .validate_entry_submission(&classical)
            .expect("classical writers work again after the relax version lands");
        chain_rehearsal_record(namespace);
    }

    /// Prints the record the enforcement runbook asks for. Kept in the test so
    /// a reviewer sees the same identifiers the docs quote.
    fn chain_rehearsal_record(namespace: &str) {
        println!("rollback rehearsal: namespace={namespace} enforced=v2 relaxed=v3");
    }

    #[test]
    fn downgrade_attempts_against_hybrid_namespace_are_rejected() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature_scheme".into(),
                config: json!({"scheme": "hybrid-ed25519-mldsa65"}),
            }],
        )]);

        // A legacy bare-hex Ed25519 signature replayed against the namespace.
        let mut legacy = ed25519_signed_entry(namespace);
        legacy.signature = legacy
            .signature
            .trim_start_matches("ed25519:")
            .to_string();
        let err = ledger
            .validate_entry_submission(&legacy)
            .expect_err("legacy Ed25519 replay must fail");
        assert!(err
            .to_string()
            .contains("requires signature scheme 'hybrid-ed25519-mldsa65'"));

        // A hybrid signature relabelled as Ed25519.
        let key = hybrid_test_key();
        let mut relabelled = test_entry(namespace);
        relabelled.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut relabelled, &key, ENTRY_SIGNING_DOMAIN_V2);
        let hybrid_payload = relabelled
            .signature
            .trim_start_matches("hybrid-ed25519-mldsa65:")
            .to_string();
        relabelled.signature = format!("ed25519:{hybrid_payload}");
        let err = ledger
            .validate_entry_submission(&relabelled)
            .expect_err("relabelled hybrid signature must fail the scheme rule");
        assert!(err
            .to_string()
            .contains("requires signature scheme 'hybrid-ed25519-mldsa65'"));

        // A hybrid label with the ML-DSA component stripped off.
        let mut stripped = test_entry(namespace);
        stripped.author = key.verifying_key().to_did();
        sign_entry_hybrid(&mut stripped, &key, ENTRY_SIGNING_DOMAIN_V2);
        let hybrid_hex = stripped
            .signature
            .trim_start_matches("hybrid-ed25519-mldsa65:")
            .to_string();
        stripped.signature = format!("hybrid-ed25519-mldsa65:{}", &hybrid_hex[..128]);
        let err = ledger
            .validate_entry_submission(&stripped)
            .expect_err("stripping the ML-DSA component must fail verification");
        assert!(err
            .to_string()
            .contains("hybrid signature verification failed"));
    }

    #[test]
    fn require_signature_scheme_rejects_unknown_config_scheme() {
        let ledger = Ledger::in_memory();
        let namespace = "audit.procurement";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature_scheme".into(),
                config: json!({"scheme": "rsa-3072"}),
            }],
        )]);

        let err = ledger
            .validate_entry_submission(&test_entry(namespace))
            .expect_err("unknown configured scheme must fail closed");
        assert!(err
            .to_string()
            .contains("unsupported signature scheme label"));
    }

    #[test]
    fn update_validator_set_registers_hybrid_keys_for_commit_proofs() {
        use citizen_pqsign::{
            sign_hybrid, HybridSigningKey, COMMIT_PROOF_SIGNING_DOMAIN,
            HYBRID_SIGNATURE_SCHEME_LABEL,
        };

        let ledger = Ledger::in_memory();
        let key_a = HybridSigningKey::from_seeds(&"a1".repeat(32), &"a2".repeat(32))
            .expect("validator-a hybrid key");
        let key_b = HybridSigningKey::from_seeds(&"b1".repeat(32), &"b2".repeat(32))
            .expect("validator-b hybrid key");

        let mut validators = BTreeMap::new();
        for (validator_id, key) in [
            ("validator-a".to_string(), &key_a),
            ("validator-b".to_string(), &key_b),
        ] {
            validators.insert(
                validator_id.clone(),
                ValidatorMetadata {
                    validator_id: validator_id.clone(),
                    public_key: key.verifying_key().ed25519_public_key_hex(),
                    hybrid_public_key: Some(key.verifying_key().public_key_hex()),
                    anchors: vec!["test".into()],
                    joined_at: chrono::Utc::now(),
                    status: ValidatorStatus::Active,
                    performance: ValidatorPerformance {
                        uptime_bps: 10_000,
                        missed_prevotes: 0,
                    },
                },
            );
        }
        let snapshot = ValidatorSetSnapshot {
            height: 5,
            validators,
            quorum_bps: 6_667,
            epoch_state: EpochState {
                epoch: 0,
                epoch_length_blocks: 100,
                pending_replacements: Vec::new(),
                manifest_digest: "manifest".into(),
                last_seed: "genesis".into(),
            },
        };
        ledger
            .update_validator_set(snapshot)
            .expect("validator set with hybrid keys registers");

        let header = BlockHeader {
            height: 6,
            prev_hash: "sha256:prev".to_string(),
            entry_root: "sha256:root".to_string(),
            proposer: "validator-a".to_string(),
            timestamp: 1_736_500_500,
            commit_proof: CommitProof {
                aggregated_signature: String::new(),
                participant_ids: BTreeSet::new(),
                proof_scheme: None,
            },
        };
        let message = citizen_pqsign::commit_proof_signing_message(
            header.height,
            &citizen_crypto::hash_block_header(&header),
        );
        let mut segments = Vec::new();
        let mut participants = BTreeSet::new();
        for (validator_id, key) in [("validator-a", &key_a), ("validator-b", &key_b)] {
            let signature =
                sign_hybrid(key, COMMIT_PROOF_SIGNING_DOMAIN, message.as_bytes());
            segments.push(format!("{validator_id}:{signature}"));
            participants.insert(validator_id.to_string());
        }

        let registry = ledger.key_registry();
        let proof = CommitProof {
            aggregated_signature: segments.join("|"),
            participant_ids: participants,
            proof_scheme: Some(HYBRID_SIGNATURE_SCHEME_LABEL.to_string()),
        };
        citizen_crypto::verify_commit_proof(&registry, &header, &proof)
            .expect("hybrid commit proof verifies with keys registered from the snapshot");
    }

    #[test]
    fn require_payload_fields_accepts_nested_field_paths() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_payload_fields".into(),
                config: json!({"fields": ["wallet_signature.signer"]}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = json!({
            "wallet_signature": {
                "signer": "did:key:ed25519:abc123"
            }
        });

        ledger
            .apply_entry(entry)
            .expect("nested payload field should satisfy require_payload_fields");
    }

    #[test]
    fn require_payload_fields_rejects_missing_nested_field_paths() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_payload_fields".into(),
                config: json!({"fields": ["wallet_signature.signer"]}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.payload = json!({
            "wallet_signature": {
                "verifying_key": "deadbeef"
            }
        });

        let err = ledger
            .apply_entry(entry)
            .expect_err("missing nested signer should fail validation");
        assert!(err
            .to_string()
            .contains("payload field 'wallet_signature.signer' is required"));
    }

    #[test]
    fn privacy_flag_true_rejects_email_object_id_with_actionable_error_code() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.privacy_flag = true;
        entry.privacy_mode = PrivacyMode::Hybrid;
        entry.object_id = "person@example.com".into();

        let err = ledger
            .apply_entry(entry)
            .expect_err("email object_id should be blocked when privacy_flag=true");
        let message = err.to_string();
        assert!(message.contains("code=PRIVACY_OBJECT_ID_PII"));
        assert!(message.contains("guidance='Use a non-PII object identifier"));
    }

    #[test]
    fn privacy_flag_true_rejects_sensitive_payload_fields_with_actionable_error_code() {
        let ledger = Ledger::in_memory();
        let namespace = "forms.commitment";
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            namespace,
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )]);

        let mut entry = test_entry(namespace);
        entry.privacy_flag = true;
        entry.privacy_mode = PrivacyMode::Hybrid;
        entry.object_id = "onboarding_submission:abc123".into();
        entry.payload = json!({
            "email": "person@example.com",
            "country": "Philippines",
            "data_hash": "sha256:abc123"
        });

        let err = ledger
            .apply_entry(entry)
            .expect_err("sensitive payload fields should be blocked when privacy_flag=true");
        let message = err.to_string();
        assert!(message.contains("code=PRIVACY_PAYLOAD_PII"));
        assert!(message.contains("fields=email,country"));
    }

    fn make_test_host(storage: Arc<MemoryStorage>) -> super::LedgerWasmHost<MemoryStorage> {
        super::LedgerWasmHost {
            storage,
            engine: None,
            call_depth: 0,
            max_call_depth: 4,
            cross_call_gas_limit: 500_000,
            module_id: Some("test-module".into()),
        }
    }

    #[test]
    fn wasm_host_check_governance_fails_closed() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);
        let result = WasmHost::check_governance_approval(&host, "prop-123");
        assert_eq!(result.unwrap(), false);
    }

    #[test]
    fn wasm_host_batch_rejects_oversized_json() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);
        let big = "a".repeat(2_000_000);
        let batch = format!(
            r#"[{{"signer_did":"d","message_hex":"{big}","signature_hex":"s"}}]"#
        );
        let result = WasmHost::verify_signature_batch(&host, &batch);
        assert!(result.is_err(), "should reject oversized batch JSON");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("size"), "expected size violation: {err}");
    }

    #[test]
    fn wasm_host_batch_rejects_too_many_items() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);
        let items: Vec<String> = (0..300)
            .map(|i| {
                format!(
                    r#"{{"signer_did":"d{i}","message_hex":"m","signature_hex":"s"}}"#
                )
            })
            .collect();
        let batch = format!("[{}]", items.join(","));
        let result = WasmHost::verify_signature_batch(&host, &batch);
        assert!(result.is_err(), "should reject too many batch items");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("item"), "expected item limit violation: {err}");
    }

    fn hybrid_key_for(seed: u8) -> citizen_pqsign::HybridSigningKey {
        citizen_pqsign::HybridSigningKey::from_seeds(
            &hex::encode([seed; 32]),
            &hex::encode([seed.wrapping_add(1); 32]),
        )
        .expect("hybrid key")
    }

    #[test]
    fn wasm_host_verifies_hybrid_contract_signature_bound_to_did() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);

        let key = hybrid_key_for(11);
        let public_key_hex = key.verifying_key().public_key_hex();
        let did = format!("did:key:ed25519:{}", &public_key_hex[..64]);
        let message = "assign_admin:did:key:ed25519:tester:admin:national";
        let message_hex = hex::encode(message.as_bytes());
        let signature =
            citizen_pqsign::sign_hybrid(&key, "citizen.contract.v1", message.as_bytes());

        assert!(
            WasmHost::verify_signature_with_key(&host, &did, &message_hex, &signature, &public_key_hex)
                .expect("host call"),
            "hybrid signature should verify for the bound DID"
        );
    }

    #[test]
    fn wasm_host_rejects_hybrid_signature_for_another_did() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);

        let signer = hybrid_key_for(13);
        let attacker = hybrid_key_for(21);
        let attacker_public = attacker.verifying_key().public_key_hex();
        let victim_did = format!("did:key:ed25519:{}", &hybrid_key_for(13).verifying_key().public_key_hex()[..64]);
        let message = "assign_admin:did:key:ed25519:tester:admin:national";
        let message_hex = hex::encode(message.as_bytes());
        let signature = citizen_pqsign::sign_hybrid(
            &attacker,
            "citizen.contract.v1",
            message.as_bytes(),
        );

        assert!(
            !WasmHost::verify_signature_with_key(
                &host,
                &victim_did,
                &message_hex,
                &signature,
                &attacker_public,
            )
            .expect("host call"),
            "a caller must not verify its own key against another identity"
        );
        let _ = signer;
    }

    #[test]
    fn wasm_host_rejects_classical_signature_when_a_hybrid_key_is_required() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);

        let key = hybrid_key_for(17);
        let public_key_hex = key.verifying_key().public_key_hex();
        let did = format!("did:key:ed25519:{}", &public_key_hex[..64]);
        let message = "revoke_admin:did:key:ed25519:tester";
        let message_hex = hex::encode(message.as_bytes());

        // A plain Ed25519 signature must not satisfy the hybrid path.
        let classical = "00".repeat(64);
        assert!(
            !WasmHost::verify_signature_with_key(&host, &did, &message_hex, &classical, &public_key_hex)
                .expect("host call"),
            "classical signature must fail hybrid verification"
        );

        // And the classical host entry point must not accept a hybrid signature.
        let hybrid_signature =
            citizen_pqsign::sign_hybrid(&key, "citizen.contract.v1", message.as_bytes());
        assert!(
            WasmHost::verify_signature(&host, &did, &message_hex, &hybrid_signature).is_err(),
            "classical verification must not parse a hybrid signature"
        );
    }

    #[test]
    fn wasm_host_store_state_uses_hash_commitment() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage.clone());

        WasmHost::store_state(&host, "test-module", "counter", "42").unwrap();

        let entries = storage
            .namespace_entries(&"execution.module".to_string())
            .unwrap();
        let entry = entries
            .iter()
            .find(|e| e.action == "STATE_WRITE")
            .expect("should find STATE_WRITE entry");

        assert!(
            entry.author.contains("test-module"),
            "author should be module-scoped: {}",
            entry.author
        );
        assert_eq!(
            entry.signature.len(),
            64,
            "signature should be 64-char hex hash, not a hardcoded string"
        );
        assert_ne!(
            entry.signature, "system.execution",
            "signature must not be the old hardcoded string"
        );
        assert_eq!(
            entry
                .payload
                .get("system_generated")
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn wasm_host_write_namespace_entry_creates_ledger_entry() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage.clone());

        let payload = r#"{"object_id":"rec-001","action":"CREATE","payload":{"name":"alice","value":42}}"#;
        let receipt_json = WasmHost::write_namespace_entry(&host, "records", payload).unwrap();

        let receipt: serde_json::Value =
            serde_json::from_str(&receipt_json).expect("receipt should be valid JSON");
        assert_eq!(receipt["namespace"], "records");
        assert_eq!(receipt["object_id"], "rec-001");
        assert_eq!(receipt["action"], "CREATE");

        let entries = storage.namespace_entries(&"records".to_string()).unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.action, "CREATE");
        assert_eq!(entry.object_id, "rec-001");
        assert_eq!(entry.payload["name"], "alice");
        assert_eq!(entry.payload["value"], 42);
        assert!(entry.author.contains("test-module"));
        assert_eq!(entry.signature.len(), 64);
    }

    #[test]
    fn wasm_host_write_namespace_entry_requires_object_id() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);

        let payload = r#"{"payload":{"data":"no id"}}"#;
        let result = WasmHost::write_namespace_entry(&host, "records", payload);
        assert!(result.is_err(), "should fail without object_id");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("object_id"), "expected object_id error: {err}");
    }

    #[test]
    fn wasm_host_write_namespace_entry_default_action() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage.clone());

        let payload = r#"{"object_id":"rec-002","payload":{"x":1}}"#;
        WasmHost::write_namespace_entry(&host, "data", payload).unwrap();

        let entries = storage.namespace_entries(&"data".to_string()).unwrap();
        assert_eq!(entries[0].action, "MODULE_WRITE");
    }

    #[test]
    fn wasm_host_write_then_read_roundtrip() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage.clone());

        let payload = r#"{"object_id":"item-1","payload":{"status":"active"}}"#;
        WasmHost::write_namespace_entry(&host, "inventory", payload).unwrap();

        let read_result = WasmHost::read_namespace_entry(&host, "inventory", "item-1").unwrap();
        assert!(read_result.is_some(), "should find written entry");
        let data: serde_json::Value = serde_json::from_str(&read_result.unwrap()).unwrap();
        assert_eq!(data["status"], "active");
    }

    #[test]
    fn wasm_host_call_module_without_engine_fails() {
        let storage = Arc::new(MemoryStorage::new());
        let host = make_test_host(storage);

        let result = WasmHost::call_module(&host, "some-module", "{}");
        assert!(result.is_err(), "should fail without engine");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("engine"), "expected engine error: {err}");
    }

    #[test]
    fn wasm_host_call_module_depth_tracking() {
        let storage = Arc::new(MemoryStorage::new());
        let host = super::LedgerWasmHost {
            storage,
            engine: None,
            call_depth: 5,
            max_call_depth: 4,
            cross_call_gas_limit: 500_000,
            module_id: Some("test".into()),
        };

        let result = WasmHost::call_module(&host, "target", "{}");
        assert!(result.is_err(), "should fail at max depth");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("depth"), "expected depth error: {err}");
    }

    fn store_ctzn_state(ledger: &Ledger<MemoryStorage>, module_id: &str, key: &str, value: &str) {
        use citizen_execution::WasmHost;
        let storage = ledger.storage();
        let host = super::LedgerWasmHost {
            storage,
            engine: None,
            call_depth: 0,
            max_call_depth: 8,
            cross_call_gas_limit: 500_000,
            module_id: Some(module_id.into()),
        };
        WasmHost::store_state(&host, module_id, key, value).unwrap();
    }

    fn ctzn_namespace_with_citizenship_rule() -> NamespaceRuleset {
        namespace_with_rules(
            "civic.services",
            vec![NamespaceRule {
                name: "ctzn_citizenship_policy".into(),
                config: json!({
                    "ctzn_module_id": "ctzn-token.v1",
                    "required_schema": "citizenship",
                    "required_tier": 1,
                    "current_block_height": 500
                }),
            }],
        )
    }

    #[test]
    fn ctzn_citizenship_policy_grants_active_token_holder() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:alice", "ctzn-001");
        store_ctzn_state(&ledger, "ctzn-token.v1", "owner:ctzn-001", "did:citizen:alice");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-001", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-001", "2");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:alice".into();

        ledger.apply_entry(entry).expect("active citizen should pass");
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_non_holder() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:nobody".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("holds no CTZN tokens"));
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_revoked_token() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:bob", "ctzn-002");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-002", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-002", "2");
        store_ctzn_state(&ledger, "ctzn-token.v1", "revoked:ctzn-002", "true");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:bob".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("no qualifying active CTZN token"));
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_burned_token() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:carol", "ctzn-003");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-003", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-003", "2");
        store_ctzn_state(&ledger, "ctzn-token.v1", "burned:ctzn-003", "true");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:carol".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("no qualifying active CTZN token"));
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_insufficient_tier() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:dave", "ctzn-004");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-004", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-004", "0");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:dave".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("no qualifying active CTZN token"));
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_schema_mismatch() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:eve", "ctzn-005");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-005", "professional-license");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-005", "2");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:eve".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("no qualifying active CTZN token"));
    }

    #[test]
    fn ctzn_citizenship_policy_rejects_expired_token() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:frank", "ctzn-006");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-006", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-006", "2");
        store_ctzn_state(&ledger, "ctzn-token.v1", "expiry:ctzn-006", "400");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:frank".into();

        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("no qualifying active CTZN token"));
    }

    #[test]
    fn ctzn_citizenship_policy_accepts_any_schema_when_unspecified() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            "civic.open",
            vec![NamespaceRule {
                name: "ctzn_citizenship_policy".into(),
                config: json!({
                    "ctzn_module_id": "ctzn-token.v1",
                    "required_tier": 0
                }),
            }],
        )]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:grace", "ctzn-007");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-007", "reputation");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-007", "0");

        let mut entry = test_entry("civic.open");
        entry.author = "did:citizen:grace".into();

        ledger.apply_entry(entry).expect("any active token should pass when schema is unspecified");
    }

    #[test]
    fn ctzn_citizenship_policy_skips_invalid_finds_valid_among_multiple() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ctzn_namespace_with_citizenship_rule()]);
        store_ctzn_state(&ledger, "ctzn-token.v1", "held:did:citizen:henry", "ctzn-008,ctzn-009");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-008", "professional-license");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-008", "0");
        store_ctzn_state(&ledger, "ctzn-token.v1", "schema:ctzn-009", "citizenship");
        store_ctzn_state(&ledger, "ctzn-token.v1", "tier:ctzn-009", "2");

        let mut entry = test_entry("civic.services");
        entry.author = "did:citizen:henry".into();

        ledger.apply_entry(entry).expect("should find the qualifying token among multiple");
    }

    fn civic_namespaces() -> Vec<NamespaceRuleset> {
        vec![
            namespace_with_rules(
                "civic.proposal",
                vec![NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_PROPOSAL","CLOSE_PROPOSAL"]}),
                }],
            ),
            namespace_with_rules(
                "civic.ballot",
                vec![
                    NamespaceRule {
                        name: "civic_voting_policy".into(),
                        config: json!({
                            "proposal_namespace": "civic.proposal",
                            "valid_choices": ["yes", "no", "abstain"]
                        }),
                    },
                ],
            ),
        ]
    }

    fn open_proposal_entry(proposal_id: &str, author: &str) -> LedgerEntry {
        let mut entry = test_entry("civic.proposal");
        entry.action = "OPEN_PROPOSAL".into();
        entry.object_id = proposal_id.into();
        entry.author = author.into();
        entry.payload = json!({
            "title": "Budget Approval 2026",
            "description": "Approve the national budget for fiscal year 2026"
        });
        entry
    }

    fn ballot_entry(proposal_id: &str, choice: &str, author: &str) -> LedgerEntry {
        let mut entry = test_entry("civic.ballot");
        entry.action = "CAST_BALLOT".into();
        entry.object_id = format!("ballot-{author}-{proposal_id}");
        entry.author = author.into();
        entry.payload = json!({
            "proposal_id": proposal_id,
            "choice": choice
        });
        entry
    }

    #[test]
    fn civic_voting_accepts_valid_ballot() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-001", "governance:vote"))
            .unwrap();

        let ballot = ballot_entry("prop-001", "yes", "did:citizen:alice");
        ledger.apply_entry(ballot).expect("valid ballot should pass");
    }

    #[test]
    fn civic_voting_rejects_ballot_for_nonexistent_proposal() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());

        let ballot = ballot_entry("prop-nonexistent", "yes", "did:citizen:alice");
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("not open or does not exist"));
    }

    #[test]
    fn civic_voting_rejects_ballot_for_closed_proposal() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-002", "governance:vote"))
            .unwrap();

        let mut close = test_entry("civic.proposal");
        close.action = "CLOSE_PROPOSAL".into();
        close.object_id = "prop-002".into();
        close.author = "governance:vote".into();
        ledger.apply_entry(close).unwrap();

        let ballot = ballot_entry("prop-002", "no", "did:citizen:bob");
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("been closed"));
    }

    #[test]
    fn civic_voting_rejects_double_voting() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-003", "governance:vote"))
            .unwrap();

        let ballot1 = ballot_entry("prop-003", "yes", "did:citizen:carol");
        ledger.apply_entry(ballot1).unwrap();

        let ballot2 = ballot_entry("prop-003", "no", "did:citizen:carol");
        let err = ledger.apply_entry(ballot2).unwrap_err();
        assert!(err.to_string().contains("already cast a ballot"));
    }

    #[test]
    fn civic_voting_rejects_invalid_choice() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-004", "governance:vote"))
            .unwrap();

        let ballot = ballot_entry("prop-004", "maybe", "did:citizen:dave");
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("not in valid choices"));
    }

    #[test]
    fn civic_voting_rejects_wrong_action() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-005", "governance:vote"))
            .unwrap();

        let mut entry = test_entry("civic.ballot");
        entry.action = "SOMETHING_ELSE".into();
        entry.author = "did:citizen:eve".into();
        entry.payload = json!({"proposal_id": "prop-005", "choice": "yes"});
        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("unsupported action"));
    }

    #[test]
    fn civic_voting_different_citizens_can_vote_on_same_proposal() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger.apply_entry(open_proposal_entry("prop-006", "governance:vote"))
            .unwrap();

        ledger.apply_entry(ballot_entry("prop-006", "yes", "did:citizen:alice"))
            .unwrap();
        ledger.apply_entry(ballot_entry("prop-006", "no", "did:citizen:bob"))
            .unwrap();
        ledger.apply_entry(ballot_entry("prop-006", "abstain", "did:citizen:carol"))
            .expect("third distinct citizen should be able to vote");
    }

    fn approved_kyc_entry(did: &str, person_ref: &str) -> LedgerEntry {
        let mut entry = test_entry("identity.kyc");
        entry.action = "APPROVE_KYC".into();
        entry.object_id = did.into();
        entry.author = "did:admin:kyc".into();
        entry.payload = json!({
            "jurisdiction_path": ["ZA"],
            "person_ref": person_ref,
        });
        entry
    }

    fn seed_kyc_approval<S: LedgerStorage>(ledger: &Ledger<S>, did: &str, person_ref: &str) {
        let mut entry = test_entry("identity.kyc");
        entry.action = "APPROVE_KYC".into();
        entry.object_id = did.into();
        entry.author = "did:admin:kyc".into();
        entry.payload = json!({
            "jurisdiction_path": ["ZA"],
            "person_ref": person_ref,
        });
        ledger.storage().store_entry(entry).unwrap();
    }

    #[test]
    fn civic_voting_rejects_second_wallet_of_same_person() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger
            .apply_entry(open_proposal_entry("prop-person-1", "governance:vote"))
            .unwrap();
        // Two wallets, one verified person: the same administrator-issued
        // person reference appears on both approvals.
        seed_kyc_approval(&ledger, "did:citizen:alice-wallet-1", "person-hash-1");
        seed_kyc_approval(&ledger, "did:citizen:alice-wallet-2", "person-hash-1");

        ledger
            .apply_entry(ballot_entry("prop-person-1", "yes", "did:citizen:alice-wallet-1"))
            .expect("first wallet ballot should pass");

        let err = ledger
            .apply_entry(ballot_entry("prop-person-1", "no", "did:citizen:alice-wallet-2"))
            .unwrap_err();
        assert!(
            err.to_string().contains("one vote per verified person"),
            "expected person-level rejection, got: {err}"
        );
    }

    #[test]
    fn civic_voting_allows_distinct_persons_with_multiple_wallets() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());
        ledger
            .apply_entry(open_proposal_entry("prop-person-2", "governance:vote"))
            .unwrap();
        seed_kyc_approval(&ledger, "did:citizen:alice", "person-hash-alice");
        seed_kyc_approval(&ledger, "did:citizen:bob", "person-hash-bob");

        ledger
            .apply_entry(ballot_entry("prop-person-2", "yes", "did:citizen:alice"))
            .expect("alice should vote");
        ledger
            .apply_entry(ballot_entry("prop-person-2", "no", "did:citizen:bob"))
            .expect("bob should vote independently");
    }

    #[test]
    fn civic_voting_requires_verified_identity_when_configured() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![
            namespace_with_rules(
                "civic.proposal",
                vec![NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                }],
            ),
            namespace_with_rules(
                "civic.ballot",
                vec![NamespaceRule {
                    name: "civic_voting_policy".into(),
                    config: json!({
                        "proposal_namespace": "civic.proposal",
                        "valid_choices": ["yes", "no", "abstain"],
                        "require_registration": true
                    }),
                }],
            ),
        ]);
        ledger
            .apply_entry(open_proposal_entry("prop-gated", "governance:vote"))
            .unwrap();

        let err = ledger
            .apply_entry(ballot_entry("prop-gated", "yes", "did:citizen:unverified"))
            .unwrap_err();
        assert!(
            err.to_string().contains("only verified voters may vote"),
            "expected registration requirement, got: {err}"
        );
    }

    #[test]
    fn kyc_approval_rejects_duplicate_person_reference() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![
            namespace_with_rules(
                "identity.kyc",
                vec![NamespaceRule {
                    name: "kyc_verification_policy".into(),
                    config: json!({ "admin_namespace": "civic.admin" }),
                }],
            ),
            namespace_with_rules(
                "civic.admin",
                vec![NamespaceRule {
                    name: "admin_assignment_policy".into(),
                    config: json!({}),
                }],
            ),
        ]);

        let mut assign = test_entry("civic.admin");
        assign.action = "ASSIGN_ADMIN".into();
        assign.object_id = "admin-roster".into();
        assign.author = "did:admin:kyc".into();
        assign.payload = json!({ "admin_did": "did:admin:kyc" });
        ledger.apply_entry(assign).unwrap();

        for did in ["did:citizen:alice-wallet-1", "did:citizen:alice-wallet-2"] {
            let mut submit = test_entry("identity.kyc");
            submit.action = "SUBMIT_KYC".into();
            submit.object_id = did.into();
            submit.author = did.into();
            submit.payload = json!({ "full_name": "Alice", "address": "1 Main St" });
            ledger.apply_entry(submit).unwrap();
        }

        let approve_first = approved_kyc_entry("did:citizen:alice-wallet-1", "person-hash-alice");
        ledger.apply_entry(approve_first).unwrap();

        let approve_second = approved_kyc_entry("did:citizen:alice-wallet-2", "person-hash-alice");
        let err = ledger.apply_entry(approve_second).unwrap_err();
        assert!(
            err.to_string().contains("already approved for another identity"),
            "expected duplicate person rejection, got: {err}"
        );
    }

    #[test]
    fn kyc_approval_backfills_person_reference_on_legacy_identity() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![
            namespace_with_rules(
                "identity.kyc",
                vec![NamespaceRule {
                    name: "kyc_verification_policy".into(),
                    config: json!({ "admin_namespace": "civic.admin" }),
                }],
            ),
            namespace_with_rules(
                "civic.admin",
                vec![NamespaceRule {
                    name: "admin_assignment_policy".into(),
                    config: json!({}),
                }],
            ),
        ]);

        let mut assign = test_entry("civic.admin");
        assign.action = "ASSIGN_ADMIN".into();
        assign.object_id = "admin-roster".into();
        assign.author = "did:admin:kyc".into();
        assign.payload = json!({ "admin_did": "did:admin:kyc" });
        ledger.apply_entry(assign).unwrap();

        let did = "did:citizen:legacy";
        let mut submit = test_entry("identity.kyc");
        submit.action = "SUBMIT_KYC".into();
        submit.object_id = did.into();
        submit.author = did.into();
        submit.payload = json!({ "full_name": "Legacy Voter", "address": "1 Main St" });
        ledger.apply_entry(submit).unwrap();

        let mut legacy_approval = approved_kyc_entry(did, "");
        legacy_approval
            .payload
            .as_object_mut()
            .expect("payload object")
            .remove("person_ref");
        ledger
            .apply_entry(legacy_approval)
            .expect("approval without a person reference predates the rule");

        ledger
            .apply_entry(approved_kyc_entry(did, "person-hash-legacy"))
            .expect("backfilling the reference on a legacy approval should pass");

        let err = ledger
            .apply_entry(approved_kyc_entry(did, "person-hash-other"))
            .unwrap_err();
        assert!(
            err.to_string().contains("already approved"),
            "expected the identity to stay single-approval, got: {err}"
        );
    }

    // Attested enrolment tests

    fn registry_namespaces() -> Vec<NamespaceRuleset> {
        vec![
            namespace_with_rules(
                "civic.admin",
                vec![NamespaceRule {
                    name: "admin_assignment_policy".into(),
                    config: json!({}),
                }],
            ),
            namespace_with_rules(
                "civic.registry",
                vec![NamespaceRule {
                    name: "voter_registration_policy".into(),
                    config: json!({
                        "admin_namespace": "civic.admin",
                        "kyc_namespace": "identity.kyc",
                        "require_person_ref": true
                    }),
                }],
            ),
            namespace_with_rules(
                "civic.proposal",
                vec![NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_PROPOSAL","CLOSE_PROPOSAL"]}),
                }],
            ),
            namespace_with_rules(
                "civic.ballot",
                vec![NamespaceRule {
                    name: "civic_voting_policy".into(),
                    config: json!({
                        "proposal_namespace": "civic.proposal",
                        "valid_choices": ["yes", "no", "abstain"],
                        "registry_namespace": "civic.registry",
                        "require_registration": true
                    }),
                }],
            ),
        ]
    }

    fn assign_registrar<S: LedgerStorage>(ledger: &Ledger<S>, admin_did: &str) {
        let mut entry = test_entry("civic.admin");
        entry.action = "ASSIGN_ADMIN".into();
        entry.object_id = "admin-roster".into();
        entry.author = admin_did.into();
        entry.payload = json!({ "admin_did": admin_did });
        ledger.apply_entry(entry).unwrap();
    }

    fn attestation_entry(
        voter_did: &str,
        jurisdiction: &[&str],
        person_ref: &str,
        author: &str,
    ) -> LedgerEntry {
        let mut entry = test_entry("civic.registry");
        entry.action = "REGISTER_VOTER".into();
        entry.object_id = voter_did.into();
        entry.author = author.into();
        entry.payload = json!({
            "voter_did": voter_did,
            "jurisdiction_path": jurisdiction,
            "person_ref": person_ref,
        });
        entry
    }

    #[test]
    fn attested_registration_requires_a_registrar() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(registry_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");

        let rogue = attestation_entry(
            "did:citizen:alice",
            &["PH", "NCR"],
            "person-hash-alice",
            "did:citizen:rogue",
        );
        let err = ledger.apply_entry(rogue).unwrap_err();
        assert!(
            err.to_string().contains("not an authorized admin"),
            "expected registrar gate, got: {err}"
        );

        let attested = attestation_entry(
            "did:citizen:alice",
            &["PH", "NCR"],
            "person-hash-alice",
            "did:admin:registrar",
        );
        ledger
            .apply_entry(attested)
            .expect("registrar attestation should be accepted");
    }

    #[test]
    fn attested_registration_requires_jurisdiction_and_person_reference() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(registry_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");

        let no_ref = attestation_entry("did:citizen:bob", &["PH"], "", "did:admin:registrar");
        let err = ledger.apply_entry(no_ref).unwrap_err();
        assert!(
            err.to_string().contains("requires payload.person_ref"),
            "expected person reference requirement, got: {err}"
        );

        let no_jurisdiction =
            attestation_entry("did:citizen:bob", &[], "person-hash-bob", "did:admin:registrar");
        let err = ledger.apply_entry(no_jurisdiction).unwrap_err();
        assert!(
            err.to_string().contains("jurisdiction_path must list"),
            "expected jurisdiction requirement, got: {err}"
        );
    }

    #[test]
    fn attested_registration_rejects_the_same_person_twice() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(registry_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");

        ledger
            .apply_entry(attestation_entry(
                "did:citizen:alice-wallet-1",
                &["PH", "NCR"],
                "person-hash-alice",
                "did:admin:registrar",
            ))
            .unwrap();

        let duplicate = attestation_entry(
            "did:citizen:alice-wallet-2",
            &["PH", "NCR"],
            "person-hash-alice",
            "did:admin:registrar",
        );
        let err = ledger.apply_entry(duplicate).unwrap_err();
        assert!(
            err.to_string().contains("already registered to another DID"),
            "expected person-level rejection, got: {err}"
        );

        ledger
            .apply_entry(attestation_entry(
                "did:citizen:bob",
                &["PH", "NCR"],
                "person-hash-bob",
                "did:admin:registrar",
            ))
            .expect("a different person should register independently");
    }

    #[test]
    fn attested_registration_lets_a_kyc_free_wallet_vote() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(registry_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");
        ledger
            .apply_entry(open_proposal_entry("prop-attested", "governance:vote"))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:alice",
                &["PH", "NCR"],
                "person-hash-alice",
                "did:admin:registrar",
            ))
            .unwrap();

        ledger
            .apply_entry(ballot_entry("prop-attested", "yes", "did:citizen:alice"))
            .expect("an attested voter should vote without any KYC record");

        let stranger = ballot_entry("prop-attested", "no", "did:citizen:stranger");
        let err = ledger.apply_entry(stranger).unwrap_err();
        assert!(
            err.to_string().contains("only verified voters may vote"),
            "expected registration gate, got: {err}"
        );
    }

    #[test]
    fn voter_registration_revocation_removes_voting_rights() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(registry_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");
        ledger
            .apply_entry(open_proposal_entry("prop-revoke", "governance:vote"))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:alice",
                &["PH", "NCR"],
                "person-hash-alice",
                "did:admin:registrar",
            ))
            .unwrap();

        let mut revoke = test_entry("civic.registry");
        revoke.action = "REVOKE_VOTER".into();
        revoke.object_id = "did:citizen:alice".into();
        revoke.author = "did:admin:registrar".into();
        revoke.payload = json!({ "voter_did": "did:citizen:alice" });
        ledger.apply_entry(revoke).unwrap();

        let err = ledger
            .apply_entry(ballot_entry("prop-revoke", "yes", "did:citizen:alice"))
            .unwrap_err();
        assert!(
            err.to_string().contains("only verified voters may vote"),
            "expected a revoked voter to lose the ballot, got: {err}"
        );
    }

    fn jurisdictional_namespaces() -> Vec<NamespaceRuleset> {
        vec![
            namespace_with_rules(
                "civic.admin",
                vec![NamespaceRule {
                    name: "admin_assignment_policy".into(),
                    config: json!({}),
                }],
            ),
            namespace_with_rules(
                "civic.registry",
                vec![NamespaceRule {
                    name: "voter_registration_policy".into(),
                    config: json!({
                        "admin_namespace": "civic.admin",
                        "require_person_ref": true
                    }),
                }],
            ),
            namespace_with_rules(
                "civic.election",
                vec![NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_ELECTION","CLOSE_ELECTION"]}),
                }],
            ),
            namespace_with_rules(
                "civic.election.ballot",
                vec![
                    NamespaceRule {
                        name: "voter_jurisdiction_policy".into(),
                        config: json!({
                            "election_namespace": "civic.election",
                            "registry_namespace": "civic.registry"
                        }),
                    },
                    NamespaceRule {
                        name: "election_ballot_policy".into(),
                        config: json!({
                            "election_namespace": "civic.election",
                            "registry_namespace": "civic.registry",
                            "require_registration": true
                        }),
                    },
                ],
            ),
        ]
    }

    fn jurisdictional_election(election_id: &str) -> LedgerEntry {
        let mut entry = test_entry("civic.election");
        entry.action = "OPEN_ELECTION".into();
        entry.object_id = election_id.into();
        entry.author = "governance:vote".into();
        entry.payload = json!({
            "title": "Attested Election",
            "election_id": election_id,
            "races": [{
                "race_id": "mayor",
                "title": "Mayor",
                "seat_type": "single",
                "max_selections": 1,
                "jurisdiction": ["PH", "NCR"],
                "candidates": [
                    {"candidate_id": "m1", "name": "Ana Cruz", "party": "Party A"},
                    {"candidate_id": "m2", "name": "Ben Cruz", "party": "Party B"}
                ]
            }]
        });
        entry
    }

    #[test]
    fn attested_jurisdiction_drives_race_eligibility() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(jurisdictional_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");
        ledger
            .apply_entry(jurisdictional_election("elec-attested"))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:manila",
                &["PH", "NCR"],
                "person-hash-manila",
                "did:admin:registrar",
            ))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:cebu",
                &["PH", "CEB"],
                "person-hash-cebu",
                "did:admin:registrar",
            ))
            .unwrap();

        ledger
            .apply_entry(election_ballot_entry(
                "elec-attested",
                json!([{"race_id": "mayor", "candidate_ids": ["m1"]}]),
                "did:citizen:manila",
            ))
            .expect("attested jurisdiction should match the race");

        let err = ledger
            .apply_entry(election_ballot_entry(
                "elec-attested",
                json!([{"race_id": "mayor", "candidate_ids": ["m2"]}]),
                "did:citizen:cebu",
            ))
            .unwrap_err();
        assert!(
            err.to_string().contains("does not match race"),
            "expected jurisdiction mismatch, got: {err}"
        );
    }

    fn pq_encrypted_ballot_entry(election_id: &str, author: &str) -> LedgerEntry {
        let mlkem_ct_hex = "ab".repeat(1088);
        let wrapped_dek_tail_hex = "cd".repeat(32 + 16);
        let reader_id = format!("did:key:x25519:{}", "22".repeat(32));
        let mut entry = test_entry("civic.election.ballot");
        entry.action = "CAST_BALLOT".into();
        entry.object_id = format!("ballot-{author}-{election_id}");
        entry.author = author.into();
        entry.payload = json!({
            "election_id": election_id,
            "race_ids": ["mayor"],
            "enc_ballot": "bm9uY2UraGVyZQ==",
            "epk": "11".repeat(32),
            "wrapped_dek": format!("02{}{}{}", "00".repeat(24), mlkem_ct_hex, wrapped_dek_tail_hex),
            "wrap_context": format!("{election_id}:{reader_id}"),
            "reader_id": reader_id,
            "wrap_version": 2,
            "kem_algorithm": "x25519-mlkem768-hkdfsha256-xchacha20poly1305"
        });
        entry
    }

    #[test]
    fn pq_encrypted_ballot_passes_wrap_validation() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(jurisdictional_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");
        ledger
            .apply_entry(jurisdictional_election("elec-pq"))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:manila",
                &["PH", "NCR"],
                "person-hash-manila",
                "did:admin:registrar",
            ))
            .unwrap();

        ledger
            .apply_entry(pq_encrypted_ballot_entry("elec-pq", "did:citizen:manila"))
            .expect("post-quantum encrypted ballot should validate against the wrap policy");

        let err = ledger
            .apply_entry(pq_encrypted_ballot_entry("elec-pq", "did:citizen:manila"))
            .unwrap_err();
        assert!(
            err.to_string().contains("already cast a ballot"),
            "expected one-ballot-per-wallet enforcement, got: {err}"
        );
    }

    #[test]
    fn pq_encrypted_ballot_rejects_missing_or_malformed_wrap_fields() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(jurisdictional_namespaces());
        assign_registrar(&ledger, "did:admin:registrar");
        ledger
            .apply_entry(jurisdictional_election("elec-pq-bad"))
            .unwrap();
        ledger
            .apply_entry(attestation_entry(
                "did:citizen:manila",
                &["PH", "NCR"],
                "person-hash-manila",
                "did:admin:registrar",
            ))
            .unwrap();

        let cases: Vec<(&str, serde_json::Value, &str)> = vec![
            (
                "missing wrapped_dek",
                json!({"wrapped_dek": null}),
                "wrapped_dek",
            ),
            (
                "short wrapped_dek",
                json!({"wrapped_dek": "02abcd"}),
                "hybrid wrap",
            ),
            (
                "non-hex epk",
                json!({"epk": "zz".repeat(32)}),
                "payload.epk",
            ),
            (
                "wrong wrap_version",
                json!({"wrap_version": 1}),
                "wrap_version",
            ),
            (
                "wrong kem algorithm",
                json!({"kem_algorithm": "x25519-only"}),
                "kem_algorithm",
            ),
            (
                "empty race_ids",
                json!({"race_ids": []}),
                "at least one race_id",
            ),
        ];

        for (name, patch, expected) in cases {
            let mut entry = pq_encrypted_ballot_entry("elec-pq-bad", "did:citizen:manila");
            if let Some(object) = patch.as_object() {
                for (key, value) in object {
                    if value.is_null() {
                        entry.payload.as_object_mut().unwrap().remove(key);
                    } else {
                        entry.payload[key] = value.clone();
                    }
                }
            }
            let err = ledger.apply_entry(entry).unwrap_err();
            assert!(
                err.to_string().contains(expected),
                "{name}: expected '{expected}', got: {err}"
            );
        }
    }

    #[test]
    fn civic_voting_rejects_missing_proposal_id() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(civic_namespaces());

        let mut entry = test_entry("civic.ballot");
        entry.action = "CAST_BALLOT".into();
        entry.author = "did:citizen:frank".into();
        entry.payload = json!({"choice": "yes"});
        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("proposal_id is required"));
    }


    // ── Checkpoint anchor tests ────────────────────────────────────────

    fn slhdsa_anchor_key() -> citizen_pqsign::SlhDsaSigningKey {
        citizen_pqsign::SlhDsaSigningKey::from_seed_hex(&hex::encode(
            [13u8; citizen_pqsign::SLH_DSA_KEYGEN_SEED_BYTES],
        ))
        .expect("anchor key")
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

    fn anchor_entry(height: u64, block_hash: &str, public_key: &str, signature: &str) -> LedgerEntry {
        let mut entry = test_entry("checkpoint.anchor");
        entry.action = "ANCHOR_CHECKPOINT".into();
        entry.object_id = format!("anchor-{height}");
        entry.payload = json!({
            "height": height,
            "block_hash": block_hash,
            "anchor_public_key": public_key,
            "anchor_signature": signature,
        });
        entry
    }

    fn anchor_namespace(public_key: &str) -> Vec<NamespaceRuleset> {
        vec![namespace_with_rules(
            "checkpoint.anchor",
            vec![NamespaceRule {
                name: "checkpoint_anchor_policy".into(),
                config: json!({"allowed_anchor_keys": [public_key]}),
            }],
        )]
    }

    #[test]
    fn checkpoint_anchor_policy_accepts_a_signed_anchor_once() {
        let key = slhdsa_anchor_key();
        let public_key = key.verifying_key().public_key_hex();
        let ledger = Ledger::in_memory();
        ledger.storage().store_block(anchor_block(0)).unwrap();
        ledger.storage().store_block(anchor_block(1)).unwrap();
        ledger.bootstrap_namespaces(anchor_namespace(&public_key));

        let block_hash = hash_block_header(&anchor_block(1).header);
        let signature = citizen_pqsign::sign_slhdsa(
            &key,
            SLH_DSA_SIGNING_DOMAIN,
            checkpoint_anchor_message(1, &block_hash).as_bytes(),
        );
        let entry = anchor_entry(1, &block_hash, &public_key, &signature);
        ledger.apply_entry(entry.clone()).expect("valid anchor");

        ledger
            .validate_entry(&entry)
            .expect("re-validating the stored anchor must be idempotent");

        let mut duplicate = entry.clone();
        duplicate.entry_id = Uuid::new_v4();
        let err = ledger
            .validate_entry(&duplicate)
            .expect_err("anchoring the same height twice must be rejected");
        assert!(err
            .to_string()
            .contains("must be greater than the last anchor"));
    }

    #[test]
    fn checkpoint_anchor_policy_rejects_invalid_anchors() {
        let key = slhdsa_anchor_key();
        let public_key = key.verifying_key().public_key_hex();
        let ledger = Ledger::in_memory();
        ledger.storage().store_block(anchor_block(0)).unwrap();
        ledger.storage().store_block(anchor_block(1)).unwrap();
        ledger.bootstrap_namespaces(anchor_namespace(&public_key));

        let block_hash = hash_block_header(&anchor_block(1).header);
        let signature = citizen_pqsign::sign_slhdsa(
            &key,
            SLH_DSA_SIGNING_DOMAIN,
            checkpoint_anchor_message(1, &block_hash).as_bytes(),
        );

        let unknown_key = "ab".repeat(32);
        let err = ledger
            .validate_entry(&anchor_entry(1, &block_hash, &unknown_key, &signature))
            .expect_err("anchor key outside the allowlist must be rejected");
        assert!(err.to_string().contains("not in allowed_anchor_keys"));

        let err = ledger
            .validate_entry(&anchor_entry(5, &block_hash, &public_key, &signature))
            .expect_err("anchoring beyond the chain tip must be rejected");
        assert!(err.to_string().contains("chain tip"));

        let err = ledger
            .validate_entry(&anchor_entry(1, &"00".repeat(32), &public_key, &signature))
            .expect_err("a block hash that does not match the stored block must be rejected");
        assert!(err.to_string().contains("block hash mismatch"));

        let mut wrong_action = anchor_entry(1, &block_hash, &public_key, &signature);
        wrong_action.action = "RECORD_EVENT".into();
        let err = ledger
            .validate_entry(&wrong_action)
            .expect_err("only ANCHOR_CHECKPOINT is accepted");
        assert!(err.to_string().contains("only ANCHOR_CHECKPOINT is accepted"));

        let mut missing_signature = anchor_entry(1, &block_hash, &public_key, &signature);
        missing_signature
            .payload
            .as_object_mut()
            .expect("payload object")
            .remove("anchor_signature");
        let err = ledger
            .validate_entry(&missing_signature)
            .expect_err("anchor signature is required");
        assert!(err.to_string().contains("anchor_signature is required"));

        let empty_allowlist = Ledger::in_memory();
        empty_allowlist.storage().store_block(anchor_block(0)).unwrap();
        empty_allowlist.storage().store_block(anchor_block(1)).unwrap();
        empty_allowlist.bootstrap_namespaces(vec![namespace_with_rules(
            "checkpoint.anchor",
            vec![NamespaceRule {
                name: "checkpoint_anchor_policy".into(),
                config: json!({"allowed_anchor_keys": []}),
            }],
        )]);
        let err = empty_allowlist
            .validate_entry(&anchor_entry(1, &block_hash, &public_key, &signature))
            .expect_err("an empty anchor allowlist must fail closed");
        assert!(err.to_string().contains("at least one allowed_anchor_keys"));
    }

    // ── Election ballot tests ──────────────────────────────────────────

    fn election_namespaces() -> Vec<NamespaceRuleset> {
        vec![
            namespace_with_rules(
                "civic.election",
                vec![NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_ELECTION","CLOSE_ELECTION"]}),
                }],
            ),
            namespace_with_rules(
                "civic.election.ballot",
                vec![NamespaceRule {
                    name: "election_ballot_policy".into(),
                    config: json!({
                        "election_namespace": "civic.election"
                    }),
                }],
            ),
        ]
    }

    fn open_election_entry(election_id: &str, author: &str) -> LedgerEntry {
        let mut entry = test_entry("civic.election");
        entry.action = "OPEN_ELECTION".into();
        entry.object_id = election_id.into();
        entry.author = author.into();
        entry.payload = json!({
            "title": "2026 National Elections",
            "election_id": election_id,
            "races": [
                {
                    "race_id": "president",
                    "title": "President",
                    "seat_type": "single",
                    "max_selections": 1,
                    "candidates": [
                        {"candidate_id": "p1", "name": "Alice Reyes", "party": "Party A"},
                        {"candidate_id": "p2", "name": "Bob Santos", "party": "Party B"}
                    ]
                },
                {
                    "race_id": "senator",
                    "title": "Senator (Top 12)",
                    "seat_type": "multi",
                    "max_selections": 12,
                    "candidates": [
                        {"candidate_id": "s1", "name": "Carol Cruz", "party": "Party A"},
                        {"candidate_id": "s2", "name": "Dave Lim", "party": "Party B"},
                        {"candidate_id": "s3", "name": "Eve Tan", "party": "Party C"}
                    ]
                },
                {
                    "race_id": "congressman-d3",
                    "title": "Congressman, District 3",
                    "seat_type": "single",
                    "max_selections": 1,
                    "candidates": [
                        {"candidate_id": "c1", "name": "Frank Wu", "party": "Party A"},
                        {"candidate_id": "c2", "name": "Grace Ngo", "party": "Party B"}
                    ]
                }
            ]
        });
        entry
    }

    fn election_ballot_entry(
        election_id: &str,
        selections: serde_json::Value,
        author: &str,
    ) -> LedgerEntry {
        let mut entry = test_entry("civic.election.ballot");
        entry.action = "CAST_BALLOT".into();
        entry.object_id = format!("ballot-{author}-{election_id}");
        entry.author = author.into();
        entry.payload = json!({
            "election_id": election_id,
            "selections": selections
        });
        entry
    }

    #[test]
    fn reconstruct_election_reads_inline_races_and_applies_race_changes() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-inline", "governance:vote"))
            .unwrap();

        let (election, races) = ledger.reconstruct_election("elec-inline").unwrap();
        assert_eq!(election["title"], "2026 National Elections");
        assert_eq!(races.len(), 3, "inline races from OPEN_ELECTION must appear");

        let mut add_race = test_entry("civic.election");
        add_race.action = "ADD_RACE".into();
        add_race.object_id = "elec-inline".into();
        add_race.author = "governance:vote".into();
        add_race.payload = json!({
            "election_id": "elec-inline",
            "race": {"race_id": "mayor", "title": "Mayor", "candidates": []}
        });
        ledger.storage().store_entry(add_race).unwrap();

        let (_, races) = ledger.reconstruct_election("elec-inline").unwrap();
        assert_eq!(races.len(), 4, "ADD_RACE appends a new race");

        let mut replace_race = test_entry("civic.election");
        replace_race.action = "ADD_RACE".into();
        replace_race.object_id = "elec-inline".into();
        replace_race.author = "governance:vote".into();
        replace_race.payload = json!({
            "election_id": "elec-inline",
            "race": {"race_id": "president", "title": "President (updated)", "candidates": []}
        });
        ledger.storage().store_entry(replace_race).unwrap();

        let (_, races) = ledger.reconstruct_election("elec-inline").unwrap();
        assert_eq!(races.len(), 4, "re-adding a race id replaces instead of duplicating");
        assert!(races
            .iter()
            .any(|race| race["race_id"] == "president" && race["title"] == "President (updated)"));

        let mut remove_race = test_entry("civic.election");
        remove_race.action = "REMOVE_RACE".into();
        remove_race.object_id = "elec-inline".into();
        remove_race.author = "governance:vote".into();
        remove_race.payload = json!({"election_id": "elec-inline", "race_id": "mayor"});
        ledger.storage().store_entry(remove_race).unwrap();

        let (_, races) = ledger.reconstruct_election("elec-inline").unwrap();
        assert_eq!(races.len(), 3, "REMOVE_RACE drops the race");
        assert!(!races.iter().any(|race| race["race_id"] == "mayor"));
    }

    #[test]
    fn election_ballot_accepts_valid_multi_race_ballot() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-2026", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-2026",
            json!([
                {"race_id": "president", "candidate_ids": ["p1"]},
                {"race_id": "senator", "candidate_ids": ["s1", "s2", "s3"]},
                {"race_id": "congressman-d3", "candidate_ids": ["c2"]}
            ]),
            "did:citizen:alice",
        );
        ledger.apply_entry(ballot).expect("valid multi-race ballot");
    }

    #[test]
    fn election_ballot_accepts_partial_race_selections() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-partial", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-partial",
            json!([
                {"race_id": "president", "candidate_ids": ["p2"]}
            ]),
            "did:citizen:bob",
        );
        ledger
            .apply_entry(ballot)
            .expect("voting only in some races is fine");
    }

    #[test]
    fn election_ballot_rejects_nonexistent_election() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());

        let ballot = election_ballot_entry(
            "elec-nope",
            json!([{"race_id": "president", "candidate_ids": ["p1"]}]),
            "did:citizen:carol",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("not open or does not exist"));
    }

    #[test]
    fn election_ballot_rejects_closed_election() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-closed", "governance:vote"))
            .unwrap();

        let mut close = test_entry("civic.election");
        close.action = "CLOSE_ELECTION".into();
        close.object_id = "elec-closed".into();
        close.author = "governance:vote".into();
        ledger.apply_entry(close).unwrap();

        let ballot = election_ballot_entry(
            "elec-closed",
            json!([{"race_id": "president", "candidate_ids": ["p1"]}]),
            "did:citizen:dave",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("been closed"));
    }

    #[test]
    fn election_ballot_rejects_double_voting() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-double", "governance:vote"))
            .unwrap();

        let b1 = election_ballot_entry(
            "elec-double",
            json!([{"race_id": "president", "candidate_ids": ["p1"]}]),
            "did:citizen:eve",
        );
        ledger.apply_entry(b1).unwrap();

        let b2 = election_ballot_entry(
            "elec-double",
            json!([{"race_id": "president", "candidate_ids": ["p2"]}]),
            "did:citizen:eve",
        );
        let err = ledger.apply_entry(b2).unwrap_err();
        assert!(err.to_string().contains("already cast a ballot"));
    }

    #[test]
    fn election_ballot_rejects_second_wallet_of_same_person() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-person", "governance:vote"))
            .unwrap();
        seed_kyc_approval(&ledger, "did:citizen:eve-wallet-1", "person-hash-eve");
        seed_kyc_approval(&ledger, "did:citizen:eve-wallet-2", "person-hash-eve");

        let first = election_ballot_entry(
            "elec-person",
            json!([{"race_id": "president", "candidate_ids": ["p1"]}]),
            "did:citizen:eve-wallet-1",
        );
        ledger
            .apply_entry(first)
            .expect("first wallet ballot should pass");

        let second = election_ballot_entry(
            "elec-person",
            json!([{"race_id": "president", "candidate_ids": ["p2"]}]),
            "did:citizen:eve-wallet-2",
        );
        let err = ledger.apply_entry(second).unwrap_err();
        assert!(
            err.to_string().contains("one vote per verified person"),
            "expected person-level rejection, got: {err}"
        );
    }

    #[test]
    fn election_ballot_requires_verified_identity_when_configured() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![
            namespace_with_rules(
                "civic.election",
                vec![NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions":["OPEN_ELECTION","CLOSE_ELECTION"]}),
                }],
            ),
            namespace_with_rules(
                "civic.election.ballot",
                vec![NamespaceRule {
                    name: "election_ballot_policy".into(),
                    config: json!({
                        "election_namespace": "civic.election",
                        "require_registration": true
                    }),
                }],
            ),
        ]);
        ledger
            .apply_entry(open_election_entry("elec-gated", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-gated",
            json!([{"race_id": "president", "candidate_ids": ["p1"]}]),
            "did:citizen:unverified",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(
            err.to_string().contains("only verified voters may vote"),
            "expected registration requirement, got: {err}"
        );
    }

    #[test]
    fn election_ballot_rejects_invalid_candidate() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-cand", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-cand",
            json!([{"race_id": "president", "candidate_ids": ["hacker"]}]),
            "did:citizen:frank",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("not valid for race"));
    }

    #[test]
    fn election_ballot_rejects_excess_selections() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-excess", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-excess",
            json!([{"race_id": "president", "candidate_ids": ["p1", "p2"]}]),
            "did:citizen:grace",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("allows 1 selections"));
    }

    #[test]
    fn election_ballot_rejects_duplicate_candidate_in_race() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-dup", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-dup",
            json!([{"race_id": "senator", "candidate_ids": ["s1", "s1"]}]),
            "did:citizen:heidi",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("duplicate candidate"));
    }

    #[test]
    fn election_ballot_rejects_invalid_race_id() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-race", "governance:vote"))
            .unwrap();

        let ballot = election_ballot_entry(
            "elec-race",
            json!([{"race_id": "governor", "candidate_ids": ["g1"]}]),
            "did:citizen:ivan",
        );
        let err = ledger.apply_entry(ballot).unwrap_err();
        assert!(err.to_string().contains("not found in election"));
    }

    #[test]
    fn election_ballot_rejects_wrong_action() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-action", "governance:vote"))
            .unwrap();

        let mut entry = test_entry("civic.election.ballot");
        entry.action = "VOTE_HARDER".into();
        entry.author = "did:citizen:judy".into();
        entry.payload = json!({"election_id": "elec-action", "selections": []});
        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("unsupported action"));
    }

    #[test]
    fn election_ballot_rejects_missing_election_id() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());

        let mut entry = test_entry("civic.election.ballot");
        entry.action = "CAST_BALLOT".into();
        entry.author = "did:citizen:karl".into();
        entry.payload = json!({"selections": []});
        let err = ledger.apply_entry(entry).unwrap_err();
        assert!(err.to_string().contains("election_id is required"));
    }

    #[test]
    fn election_ballot_different_citizens_can_vote() {
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(election_namespaces());
        ledger
            .apply_entry(open_election_entry("elec-multi", "governance:vote"))
            .unwrap();

        ledger
            .apply_entry(election_ballot_entry(
                "elec-multi",
                json!([
                    {"race_id": "president", "candidate_ids": ["p1"]},
                    {"race_id": "senator", "candidate_ids": ["s1", "s3"]}
                ]),
                "did:citizen:alice",
            ))
            .unwrap();
        ledger
            .apply_entry(election_ballot_entry(
                "elec-multi",
                json!([
                    {"race_id": "president", "candidate_ids": ["p2"]},
                    {"race_id": "senator", "candidate_ids": ["s2"]},
                    {"race_id": "congressman-d3", "candidate_ids": ["c1"]}
                ]),
                "did:citizen:bob",
            ))
            .unwrap();
        ledger
            .apply_entry(election_ballot_entry(
                "elec-multi",
                json!([{"race_id": "congressman-d3", "candidate_ids": ["c2"]}]),
                "did:citizen:carol",
            ))
            .expect("third distinct citizen should be able to vote");
    }

    #[test]
    fn rate_limit_policy_allows_under_limit() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "test.ratelimit".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "test".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "rate_limit_policy".into(),
                config: json!({"max_writes_per_window": 3, "window_secs": 3600}),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        for i in 0..3 {
            ledger
                .apply_entry(rl_test_entry("test.ratelimit", &format!("author-{i}")))
                .unwrap();
        }
    }

    #[test]
    fn rate_limit_policy_rejects_over_limit() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "test.ratelimit2".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "test".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "rate_limit_policy".into(),
                config: json!({"max_writes_per_window": 2, "window_secs": 3600}),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        let author = "did:test:same-author";
        ledger.apply_entry(rl_test_entry("test.ratelimit2", author)).unwrap();
        ledger.apply_entry(rl_test_entry("test.ratelimit2", author)).unwrap();
        let result = ledger.apply_entry(rl_test_entry("test.ratelimit2", author));
        assert!(result.is_err(), "third entry from same author should be rejected");
    }

    #[test]
    fn rate_limit_policy_different_authors_not_affected() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "test.ratelimit3".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "test".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "rate_limit_policy".into(),
                config: json!({"max_writes_per_window": 1, "window_secs": 3600}),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        ledger.apply_entry(rl_test_entry("test.ratelimit3", "did:test:alice")).unwrap();
        ledger.apply_entry(rl_test_entry("test.ratelimit3", "did:test:bob")).unwrap();
        ledger.apply_entry(rl_test_entry("test.ratelimit3", "did:test:carol")).unwrap();
    }

    fn rl_test_entry(namespace: &str, author: &str) -> LedgerEntry {
        LedgerEntry {
            entry_id: Uuid::new_v4(),
            namespace: namespace.to_string(),
            action: "CREATE".into(),
            object_id: Uuid::new_v4().to_string(),
            payload: json!({}),
            privacy_flag: false,
            privacy_mode: PrivacyMode::None,
            payload_commitment: None,
            ciphertext_hex: None,
            nonce_hex: None,
            salt_hex: None,
            kdf_params: None,
            consent_receipt: None,
            authorized_readers: vec![],
            custodian_policy_id: None,
            field_reader_acls: Default::default(),
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            author: author.to_string(),
            signature: "test-sig".into(),
            timestamp: chrono::Utc::now().timestamp(),
        }
    }

    // ── Module ownership tests ─────────────────────────────────────

    fn module_test_entry(action: &str, module_id: &str, author: &str) -> LedgerEntry {
        LedgerEntry {
            entry_id: Uuid::new_v4(),
            namespace: "execution.module".to_string(),
            action: action.to_string(),
            object_id: module_id.to_string(),
            payload: json!({
                "module_id": module_id,
                "module_class": "governance",
                "wasm_hash": "sha256:abc123",
                "audit_hash": "sha256:def456",
                "wasm_bytes": "AGFzbQ==",
            }),
            privacy_flag: false,
            privacy_mode: PrivacyMode::None,
            payload_commitment: None,
            ciphertext_hex: None,
            nonce_hex: None,
            salt_hex: None,
            kdf_params: None,
            consent_receipt: None,
            authorized_readers: vec![],
            custodian_policy_id: None,
            field_reader_acls: Default::default(),
            key_wrapped_secrets: vec![],
            revocation_events: vec![],
            author: author.to_string(),
            signature: "test-sig".into(),
            timestamp: chrono::Utc::now().timestamp(),
        }
    }

    #[test]
    fn module_ownership_allows_deployer_to_register() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "execution.module".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "wasm_runtime_policy".into(),
                config: json!({
                    "allowed_module_classes": ["governance"],
                    "required_governance_approvals": 1
                }),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        ledger
            .apply_entry(module_test_entry(
                "REGISTER_MODULE",
                "module:my-contract",
                "did:web:alice",
            ))
            .expect("first registration by deployer should succeed");
    }

    #[test]
    fn module_ownership_allows_deployer_to_upgrade() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "execution.module".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "wasm_runtime_policy".into(),
                config: json!({
                    "allowed_module_classes": ["governance"],
                    "required_governance_approvals": 1
                }),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        ledger
            .apply_entry(module_test_entry(
                "REGISTER_MODULE",
                "module:upgrade-test",
                "did:web:alice",
            ))
            .unwrap();

        // Same author can register again (upgrade)
        ledger
            .apply_entry(module_test_entry(
                "REGISTER_MODULE",
                "module:upgrade-test",
                "did:web:alice",
            ))
            .expect("original deployer should be able to upgrade their own module");
    }

    #[test]
    fn module_ownership_rejects_non_deployer_upgrade() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "execution.module".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "wasm_runtime_policy".into(),
                config: json!({
                    "allowed_module_classes": ["governance"],
                    "required_governance_approvals": 1
                }),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        // Alice deploys
        ledger
            .apply_entry(module_test_entry(
                "REGISTER_MODULE",
                "module:protected",
                "did:web:alice",
            ))
            .unwrap();

        // Bob tries to upgrade — must fail
        let result = ledger.apply_entry(module_test_entry(
            "REGISTER_MODULE",
            "module:protected",
            "did:web:bob",
        ));
        assert!(
            result.is_err(),
            "non-deployer must NOT be able to upgrade a module they don't own"
        );
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("owned by"),
            "error should mention ownership, got: {err_msg}"
        );
    }

    #[test]
    fn module_ownership_rejects_non_deployer_activate() {
        let ruleset = NamespaceRuleset {
            descriptor: NamespaceDescriptor {
                namespace: "execution.module".into(),
                version: 1,
                rules_hash: "0xabc".into(),
                governed_by: "governance.vote".into(),
            },
            writers: BTreeSet::new(),
            validators: vec![NamespaceRule {
                name: "wasm_runtime_policy".into(),
                config: json!({
                    "allowed_module_classes": ["governance"],
                    "required_governance_approvals": 1
                }),
            }],
        };
        let ledger = Ledger::in_memory();
        ledger.bootstrap_namespaces(vec![ruleset]);

        // Alice deploys
        ledger
            .apply_entry(module_test_entry(
                "REGISTER_MODULE",
                "module:activate-test",
                "did:web:alice",
            ))
            .unwrap();

        // Bob tries to activate — must fail
        let mut activate_entry = module_test_entry(
            "ACTIVATE_MODULE",
            "module:activate-test",
            "did:web:bob",
        );
        activate_entry.payload = json!({
            "module_id": "module:activate-test",
            "governance_approvals": 1
        });

        let result = ledger.apply_entry(activate_entry);
        assert!(
            result.is_err(),
            "non-deployer must NOT be able to activate a module they don't own"
        );
    }

    fn governance_ledger() -> (Ledger<MemoryStorage>, BTreeMap<String, ValidatorKeypair>) {
        let ledger = Ledger::in_memory();
        let members = [
            ("validator-a", 11u8),
            ("validator-b", 22u8),
            ("validator-c", 33u8),
        ];
        let mut keypairs = BTreeMap::new();
        let mut validators = BTreeMap::new();
        for (id, seed) in members {
            let keypair =
                ValidatorKeypair::from_secret_bytes(id.to_string(), &[seed; 32]).expect("seed");
            validators.insert(
                id.to_string(),
                ValidatorMetadata {
                    validator_id: id.to_string(),
                    public_key: verifying_key_to_string(keypair.verifying_key()),
                    hybrid_public_key: None,
                    anchors: vec!["test".into()],
                    joined_at: chrono::Utc::now(),
                    status: ValidatorStatus::Active,
                    performance: ValidatorPerformance {
                        uptime_bps: 10_000,
                        missed_prevotes: 0,
                    },
                },
            );
            keypairs.insert(id.to_string(), keypair);
        }
        ledger
            .update_validator_set(ValidatorSetSnapshot {
                height: 1,
                validators,
                quorum_bps: 6_667,
                epoch_state: EpochState {
                    epoch: 0,
                    epoch_length_blocks: 100,
                    pending_replacements: Vec::new(),
                    manifest_digest: "manifest".into(),
                    last_seed: "genesis".into(),
                },
            })
            .expect("validator set");
        ledger.bootstrap_namespaces(vec![namespace_with_rules(
            GOVERNANCE_VOTE_NAMESPACE,
            vec![
                NamespaceRule {
                    name: "allowed_actions".into(),
                    config: json!({"actions": ["PROPOSE", "VOTE", "CANCEL"]}),
                },
                NamespaceRule {
                    name: "require_signature".into(),
                    config: json!({}),
                },
                NamespaceRule {
                    name: "require_signature_scheme".into(),
                    config: json!({"scheme": "ed25519"}),
                },
            ],
        )]);
        (ledger, keypairs)
    }

    fn governed_ruleset() -> NamespaceRuleset {
        namespace_with_rules(
            "mesh.gov",
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        )
    }

    fn propose_entry(validator: &str) -> LedgerEntry {
        let mut entry = test_entry(GOVERNANCE_VOTE_NAMESPACE);
        entry.action = "PROPOSE".into();
        entry.object_id = "proposal-1".into();
        entry.author = validator.to_string();
        entry.payload = json!({
            "proposal_id": "proposal-1",
            "rulesets": [serde_json::to_value(governed_ruleset()).expect("ruleset json")],
            "voting_ends_at": 4_102_444_800i64,
        });
        entry.signature = "ed25519:00".into();
        entry
    }

    fn commit(ledger: &Ledger<MemoryStorage>, entry: LedgerEntry) {
        ledger
            .apply_entry_inner(entry, true)
            .expect("entry commits");
    }

    fn vote_entry(validator: &str, keypair: &ValidatorKeypair, yes: bool) -> LedgerEntry {
        vote_for("proposal-1", validator, keypair, yes)
    }

    fn vote_for(
        proposal_id: &str,
        validator: &str,
        keypair: &ValidatorKeypair,
        yes: bool,
    ) -> LedgerEntry {
        let cast_at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .expect("time")
            .with_timezone(&chrono::Utc);
        vote_entry_for_at(proposal_id, validator, keypair, yes, cast_at)
    }

    fn vote_entry_at(
        validator: &str,
        keypair: &ValidatorKeypair,
        yes: bool,
        cast_at: chrono::DateTime<chrono::Utc>,
    ) -> LedgerEntry {
        vote_entry_for_at("proposal-1", validator, keypair, yes, cast_at)
    }

    fn vote_entry_for_at(
        proposal_id: &str,
        validator: &str,
        keypair: &ValidatorKeypair,
        yes: bool,
        cast_at: chrono::DateTime<chrono::Utc>,
    ) -> LedgerEntry {
        let proposal_id = proposal_id.to_string();
        let unsigned = GovernanceVote {
            proposal_id: proposal_id.clone(),
            validator: validator.to_string(),
            vote: if yes { VoteChoice::Yes } else { VoteChoice::No },
            signature: String::new(),
            cast_at,
        };
        let signature = sign_message(keypair, governance_vote_message(&unsigned).as_bytes());
        let mut entry = test_entry(GOVERNANCE_VOTE_NAMESPACE);
        entry.action = "VOTE".into();
        entry.object_id = proposal_id.clone();
        entry.author = validator.to_string();
        entry.payload = json!({
            "proposal_id": proposal_id,
            "choice": if yes { VoteChoice::Yes } else { VoteChoice::No },
            "signature": format!("ed25519:{}", hex::encode(signature.to_bytes())),
            "cast_at": cast_at,
        });
        entry.signature = "ed25519:00".into();
        entry
    }

    #[test]
    fn governance_quorum_activates_a_namespace_deterministically() {
        let (ledger, keypairs) = governance_ledger();
        let ruleset = governed_ruleset();

        commit(&ledger, propose_entry("validator-a"));
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "a proposal alone must not activate the namespace"
        );

        commit(
            &ledger,
            vote_entry("validator-a", &keypairs["validator-a"], true),
        );
        commit(
            &ledger,
            vote_entry("validator-b", &keypairs["validator-b"], true),
        );
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "two of three votes stay below a 3/3 quorum"
        );

        commit(
            &ledger,
            vote_entry("validator-c", &keypairs["validator-c"], true),
        );
        assert_eq!(ledger.namespace_ruleset("mesh.gov"), Some(ruleset.clone()));

        let mut activated = test_entry("mesh.gov");
        activated.signature = "ed25519:00".into();
        ledger
            .validate_entry(&activated)
            .expect("an activated namespace accepts entries");

        assert_eq!(
            ledger.storage().namespace_rulesets().expect("persisted rulesets"),
            vec![ruleset.clone()],
            "activation is persisted so a restart rehydrates it"
        );

        let (replay, replay_keys) = governance_ledger();
        commit(&replay, propose_entry("validator-a"));
        for (id, keypair) in replay_keys.iter() {
            commit(&replay, vote_entry(id, keypair, true));
        }
        assert_eq!(
            replay.namespace_ruleset("mesh.gov"),
            Some(ruleset),
            "replaying the same entries activates the same namespace"
        );
    }

    #[test]
    fn governance_activation_waits_for_commit() {
        let (ledger, keypairs) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));
        for (id, keypair) in keypairs.iter() {
            ledger
                .apply_entry(vote_entry(id, keypair, true))
                .expect("vote is stored for the mempool");
        }
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "mempool applications must never activate a namespace"
        );
        assert!(
            ledger.storage().namespace_rulesets().expect("rulesets").is_empty(),
            "nothing is persisted before the votes commit"
        );

        commit(
            &ledger,
            vote_entry("validator-a", &keypairs["validator-a"], true),
        );
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "one committed vote stays below a 3/3 quorum"
        );
    }

    #[test]
    fn governance_proposal_needs_a_future_deadline() {
        let (ledger, _) = governance_ledger();

        let mut past = propose_entry("validator-a");
        let submitted_at = past.timestamp;
        past.payload["voting_ends_at"] = json!(submitted_at - 1);
        let err = ledger
            .apply_entry(past)
            .expect_err("a past deadline must be refused");
        assert!(
            err.to_string().contains("voting_ends_at must be later"),
            "{err}"
        );

        let mut missing = propose_entry("validator-a");
        missing.payload.as_object_mut().expect("payload").remove("voting_ends_at");
        let err = ledger
            .apply_entry(missing)
            .expect_err("a missing deadline must be refused");
        assert!(
            err.to_string().contains("missing field `voting_ends_at`"),
            "{err}"
        );
    }

    #[test]
    fn governance_votes_after_the_deadline_are_refused() {
        let (ledger, keypairs) = governance_ledger();
        let mut proposal = propose_entry("validator-a");
        proposal.payload["voting_ends_at"] = json!(proposal.timestamp + 2);
        commit(&ledger, proposal);

        let late = chrono::DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z")
            .expect("time")
            .with_timezone(&chrono::Utc);
        let err = ledger
            .apply_entry(vote_entry_at(
                "validator-a",
                &keypairs["validator-a"],
                true,
                late,
            ))
            .expect_err("a vote after the deadline must be refused");
        assert!(err.to_string().contains("voting period closed"), "{err}");
    }

    #[test]
    fn governance_rejects_votes_from_non_validators() {
        let (ledger, _) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));
        let outsider =
            ValidatorKeypair::from_secret_bytes("mallory".to_string(), &[9u8; 32]).expect("seed");
        let err = ledger
            .apply_entry(vote_entry("mallory", &outsider, true))
            .expect_err("a non-validator vote must be refused");
        assert!(
            err.to_string().contains("not a validator in the active set"),
            "{err}"
        );
    }

    #[test]
    fn governance_rejects_tampered_vote_signatures() {
        let (ledger, keypairs) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));
        let mut entry = vote_entry("validator-b", &keypairs["validator-b"], true);
        let signature = entry.payload["signature"]
            .as_str()
            .expect("signature")
            .to_string();
        let mut chars: Vec<char> = signature.chars().collect();
        let index = "ed25519:".len() + 10;
        chars[index] = if chars[index] == 'a' { 'b' } else { 'a' };
        entry.payload["signature"] = json!(chars.iter().collect::<String>());
        let err = ledger
            .apply_entry(entry)
            .expect_err("a mutated vote signature must be refused");
        assert!(err.to_string().contains("signature did not verify"), "{err}");
    }

    #[test]
    fn governance_refuses_outsider_proposals_and_unproposed_votes() {
        let (ledger, keypairs) = governance_ledger();
        let err = ledger
            .apply_entry(propose_entry("mallory"))
            .expect_err("an outsider cannot propose");
        assert!(
            err.to_string().contains("not a validator in the active set"),
            "{err}"
        );

        let err = ledger
            .apply_entry(vote_entry("validator-a", &keypairs["validator-a"], true))
            .expect_err("a vote needs a committed proposal");
        assert!(err.to_string().contains("unknown proposal"), "{err}");
    }

    #[test]
    fn governance_no_votes_cannot_activate() {
        let (ledger, keypairs) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));
        commit(
            &ledger,
            vote_entry("validator-a", &keypairs["validator-a"], false),
        );
        commit(
            &ledger,
            vote_entry("validator-b", &keypairs["validator-b"], false),
        );
        commit(
            &ledger,
            vote_entry("validator-c", &keypairs["validator-c"], false),
        );
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "unanimous rejection must not activate the namespace"
        );
    }

    fn cancel_entry(validator: &str, proposal_id: &str) -> LedgerEntry {
        let mut entry = test_entry(GOVERNANCE_VOTE_NAMESPACE);
        entry.action = "CANCEL".into();
        entry.object_id = proposal_id.to_string();
        entry.author = validator.to_string();
        entry.payload = json!({ "proposal_id": proposal_id });
        entry.signature = "ed25519:00".into();
        entry
    }

    #[test]
    fn governance_cancel_stops_activation() {
        let (ledger, keypairs) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));
        commit(
            &ledger,
            vote_entry("validator-a", &keypairs["validator-a"], true),
        );
        commit(
            &ledger,
            vote_entry("validator-b", &keypairs["validator-b"], true),
        );
        commit(&ledger, cancel_entry("validator-a", "proposal-1"));

        let proposal = ledger
            .governance_proposals()
            .expect("proposals")
            .into_iter()
            .find(|proposal| proposal.proposal_id == "proposal-1")
            .expect("proposal");
        assert!(proposal.cancelled, "the proposer withdrew the proposal");

        let err = ledger
            .apply_entry(vote_entry("validator-c", &keypairs["validator-c"], true))
            .expect_err("a cancelled proposal accepts no votes");
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "a cancelled proposal never activates"
        );
    }

    #[test]
    fn governance_new_proposal_supersedes_the_older_one() {
        let (ledger, keypairs) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));

        let mut second = propose_entry("validator-a");
        second.object_id = "proposal-2".into();
        second.payload["proposal_id"] = json!("proposal-2");
        second.payload["rulesets"][0]["descriptor"]["rules_hash"] = json!("rules-v2");
        commit(&ledger, second);

        let proposals = ledger.governance_proposals().expect("proposals");
        let first = proposals
            .iter()
            .find(|proposal| proposal.proposal_id == "proposal-1")
            .expect("first proposal");
        assert!(first.cancelled, "the older proposal is superseded");
        let newest = proposals
            .iter()
            .find(|proposal| proposal.proposal_id == "proposal-2")
            .expect("second proposal");
        assert!(!newest.cancelled);

        let err = ledger
            .apply_entry(vote_entry("validator-a", &keypairs["validator-a"], true))
            .expect_err("a superseded proposal accepts no votes");
        assert!(err.to_string().contains("cancelled"), "{err}");

        commit(
            &ledger,
            vote_for("proposal-2", "validator-a", &keypairs["validator-a"], true),
        );
        commit(
            &ledger,
            vote_for("proposal-2", "validator-b", &keypairs["validator-b"], true),
        );
        commit(
            &ledger,
            vote_for("proposal-2", "validator-c", &keypairs["validator-c"], true),
        );
        let ruleset = ledger
            .namespace_ruleset("mesh.gov")
            .expect("the new proposal activates");
        assert_eq!(ruleset.descriptor.rules_hash, "rules-v2");
    }

    #[test]
    fn governance_cancel_requires_a_validator_and_a_known_proposal() {
        let (ledger, _) = governance_ledger();
        commit(&ledger, propose_entry("validator-a"));

        let err = ledger
            .apply_entry(cancel_entry("mallory", "proposal-1"))
            .expect_err("an outsider cannot cancel");
        assert!(
            err.to_string().contains("not a validator in the active set"),
            "{err}"
        );

        let err = ledger
            .apply_entry(cancel_entry("validator-a", "proposal-missing"))
            .expect_err("cancelling an unknown proposal is refused");
        assert!(err.to_string().contains("unknown proposal"), "{err}");
    }

    #[test]
    fn governance_expiry_reads_the_first_class_window() {
        let (ledger, keypairs) = governance_ledger();
        let mut proposal = propose_entry("validator-a");
        let deadline = 4_102_444_800i64;
        proposal.payload["voting_ends_at"] = json!(deadline);
        commit(&ledger, proposal);

        let stored = ledger
            .governance_proposals()
            .expect("proposals")
            .into_iter()
            .find(|proposal| proposal.proposal_id == "proposal-1")
            .expect("proposal");
        assert_eq!(
            stored.voting_ends_at.map(|at| at.timestamp()),
            Some(deadline),
            "the window is a proposal field, not only a payload key"
        );

        let in_window = vote_entry("validator-a", &keypairs["validator-a"], true);
        commit(&ledger, in_window);
    }

    #[test]
    fn governance_activates_every_ruleset_in_one_proposal() {
        let (ledger, keypairs) = governance_ledger();
        let mut proposal = propose_entry("validator-a");
        let extra = namespace_with_rules(
            "mesh.other",
            vec![NamespaceRule {
                name: "require_signature".into(),
                config: json!({}),
            }],
        );
        proposal.payload["rulesets"]
            .as_array_mut()
            .expect("rulesets")
            .push(serde_json::to_value(extra).expect("ruleset json"));
        commit(&ledger, proposal);

        for (id, keypair) in keypairs.iter() {
            commit(&ledger, vote_entry(id, keypair, true));
        }

        assert!(
            ledger.namespace_ruleset("mesh.gov").is_some(),
            "the first namespace in the proposal activates"
        );
        assert!(
            ledger.namespace_ruleset("mesh.other").is_some(),
            "the second namespace activates from the same decision"
        );
        assert_eq!(
            ledger.storage().namespace_rulesets().expect("rulesets").len(),
            2,
            "both activations are persisted"
        );
    }

    #[test]
    fn governance_refuses_duplicate_namespaces_in_one_proposal() {
        let (ledger, _) = governance_ledger();
        let mut proposal = propose_entry("validator-a");
        let duplicate = serde_json::to_value(governed_ruleset()).expect("ruleset json");
        proposal.payload["rulesets"]
            .as_array_mut()
            .expect("rulesets")
            .push(duplicate);
        let err = ledger
            .apply_entry(proposal)
            .expect_err("a proposal cannot list one namespace twice");
        assert!(err.to_string().contains("lists namespace"), "{err}");
    }

    #[test]
    fn governance_retirement_removes_a_namespace() {
        let (ledger, keypairs) = governance_ledger();
        ledger
            .activate_namespace(governed_ruleset())
            .expect("seed an activated namespace");
        let mut entry = test_entry("mesh.gov");
        entry.signature = "ed25519:00".into();
        ledger
            .apply_entry(entry.clone())
            .expect("the namespace accepts entries before retirement");
        assert_eq!(
            ledger.storage().namespace_rulesets().expect("rulesets").len(),
            1
        );

        let mut proposal = propose_entry("validator-a");
        proposal.payload.as_object_mut().expect("payload").remove("rulesets");
        proposal.payload["retire"] = json!(["mesh.gov"]);
        commit(&ledger, proposal);
        for (id, keypair) in keypairs.iter() {
            commit(&ledger, vote_entry(id, keypair, true));
        }

        assert!(
            ledger.namespace_ruleset("mesh.gov").is_none(),
            "the retired namespace is gone"
        );
        assert!(
            ledger.storage().namespace_rulesets().expect("rulesets").is_empty(),
            "retirement is persisted"
        );
        let err = ledger
            .validate_entry(&entry)
            .expect_err("a retired namespace refuses new entries");
        assert!(
            matches!(err, citizen_types::ProtocolError::InvalidNamespace(_)),
            "{err}"
        );

        let retirements = ledger.namespace_retirements().expect("tombstones");
        assert_eq!(retirements.len(), 1);
        assert_eq!(retirements[0].namespace, "mesh.gov");
        assert_eq!(retirements[0].proposal_id, "proposal-1");
        assert!(retirements[0].retired_at > 0, "the tombstone records when");

        let (retirement, history) = ledger
            .retired_namespace_history("mesh.gov")
            .expect("retired history");
        assert!(retirement.is_some(), "the tombstone pairs with the history");
        assert_eq!(history.len(), 1, "the entries stay readable after retirement");
        assert_eq!(history[0].entry_id, entry.entry_id);
    }

    #[test]
    fn governance_refuses_invalid_retirement_proposals() {
        let (ledger, _) = governance_ledger();

        let mut retire_governance = propose_entry("validator-a");
        retire_governance
            .payload
            .as_object_mut()
            .expect("payload")
            .remove("rulesets");
        retire_governance.payload["retire"] = json!(["governance.vote"]);
        let err = ledger
            .apply_entry(retire_governance)
            .expect_err("governance cannot retire its own namespace");
        assert!(err.to_string().contains("retire its own namespace"), "{err}");

        let mut overlap = propose_entry("validator-a");
        overlap.payload["retire"] = json!(["mesh.gov"]);
        let err = ledger
            .apply_entry(overlap)
            .expect_err("a namespace cannot be activated and retired together");
        assert!(err.to_string().contains("twice"), "{err}");

        let mut empty = propose_entry("validator-a");
        empty.payload.as_object_mut().expect("payload").remove("rulesets");
        let err = ledger
            .apply_entry(empty)
            .expect_err("a proposal needs a decision");
        assert!(
            err.to_string()
                .contains("needs a ruleset, a namespace to retire, or a grant map"),
            "{err}"
        );
    }

    fn grants_proposal(validator: &str, grants: serde_json::Value) -> LedgerEntry {
        let mut entry = propose_entry(validator);
        entry
            .payload
            .as_object_mut()
            .expect("payload")
            .remove("rulesets");
        entry.payload["grants"] = grants;
        entry
    }

    #[test]
    fn governance_records_grants_only_on_quorum() {
        let (ledger, keypairs) = governance_ledger();
        commit(
            &ledger,
            grants_proposal(
                "validator-a",
                json!({
                    "agency:a": ["did:node:z", "did:node:a", "did:node:z"],
                    "agency:b": ["did:node:b"],
                }),
            ),
        );
        assert!(
            ledger.governance_grants().expect("grants").is_none(),
            "a proposal alone records nothing"
        );

        commit(
            &ledger,
            vote_entry("validator-a", &keypairs["validator-a"], true),
        );
        commit(
            &ledger,
            vote_entry("validator-b", &keypairs["validator-b"], true),
        );
        assert!(
            ledger.governance_grants().expect("grants").is_none(),
            "two of three votes stay below the quorum"
        );

        commit(
            &ledger,
            vote_entry("validator-c", &keypairs["validator-c"], true),
        );
        let recorded = ledger
            .governance_grants()
            .expect("grants")
            .expect("the approved map is recorded");
        assert_eq!(recorded.proposal_id, "proposal-1");
        assert_eq!(
            recorded.grants["agency:a"],
            vec!["did:node:a", "did:node:z"],
            "node ids are sorted and deduplicated"
        );
        assert_eq!(recorded.grants["agency:b"], vec!["did:node:b"]);
    }

    #[test]
    fn governance_new_grant_map_supersedes_the_pending_one() {
        let (ledger, keypairs) = governance_ledger();
        commit(
            &ledger,
            grants_proposal("validator-a", json!({"agency:a": ["did:node:a"]})),
        );
        let mut second = grants_proposal("validator-a", json!({"agency:a": ["did:node:b"]}));
        second.object_id = "proposal-2".into();
        second.payload["proposal_id"] = json!("proposal-2");
        commit(&ledger, second);

        let err = ledger
            .apply_entry(vote_entry("validator-a", &keypairs["validator-a"], true))
            .expect_err("the older grant map is superseded");
        assert!(err.to_string().contains("cancelled"), "{err}");

        commit(
            &ledger,
            vote_for("proposal-2", "validator-a", &keypairs["validator-a"], true),
        );
        commit(
            &ledger,
            vote_for("proposal-2", "validator-b", &keypairs["validator-b"], true),
        );
        commit(
            &ledger,
            vote_for("proposal-2", "validator-c", &keypairs["validator-c"], true),
        );
        let recorded = ledger
            .governance_grants()
            .expect("grants")
            .expect("the approved map is recorded");
        assert_eq!(recorded.proposal_id, "proposal-2");
        assert_eq!(recorded.grants["agency:a"], vec!["did:node:b"]);
    }

    #[test]
    fn governance_refuses_malformed_grant_maps() {
        let (ledger, _) = governance_ledger();
        for (label, grants) in [
            ("empty map", json!({})),
            ("no nodes", json!({"agency:a": []})),
            ("empty node", json!({"agency:a": [""]})),
            ("unnamed group", json!({"": ["did:node:a"]})),
        ] {
            let err = ledger
                .apply_entry(grants_proposal("validator-a", grants))
                .expect_err(label);
            assert!(
                matches!(err, citizen_types::ProtocolError::ValidationFailed(_)),
                "{label}: {err}"
            );
        }
    }
}
