use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AttemptState {
        Prepared => "prepared",
        Dispatched => "dispatched",
        Succeeded => "succeeded",
        Failed => "failed",
        Unknown => "unknown",
        Reconciled => "reconciled",
    }
    as_str(self);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectOrigin {
    Lifecycle,
    Mcp,
    Shim,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Mutate,
    Execute,
}

/// A frozen identity supplied by the future coordinator, not a verified binding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectKey {
    pub version: u32,
    pub uid: u32,
    pub canonical_path: String,
    pub device: String,
    pub inode: String,
}

impl ProjectKey {
    pub fn validate(&self) -> Result<(), InputError> {
        let p = &self.canonical_path;
        let dec = |s: &str| {
            !s.is_empty()
                && s.len() <= 20
                && s.bytes().all(|c| c.is_ascii_digit())
                && (s == "0" || !s.starts_with('0'))
                && s.parse::<u64>().is_ok()
        };
        ensure(
            self.version == 1
                && p.len() <= 2048
                && p.starts_with('/')
                && !p.ends_with('/')
                && !p.chars().any(char::is_control)
                && !p[1..]
                    .split('/')
                    .any(|s| s.is_empty() || s == "." || s == "..")
                && dec(&self.device)
                && dec(&self.inode),
            "project_key",
            InputReasonCode::InvalidProjectKey,
        )
    }
}

/// Immutable local contract identity is retained even if future admission changes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaIdentity {
    pub contract_id: String,
    pub version: u32,
    pub manifest_digest: String,
    pub schema_digest: String,
}

impl SchemaIdentity {
    pub fn validate(&self) -> Result<(), InputError> {
        validate_text("contract_id", &self.contract_id, 128)?;
        ensure(
            self.version != 0,
            "schema_version",
            InputReasonCode::InvalidSchema,
        )?;
        validate_digest("manifest_digest", &self.manifest_digest)?;
        validate_digest("schema_digest", &self.schema_digest)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedIntent {
    pub run_id: Uuid,
    pub owner_lineage: String,
    pub invocation_id: Uuid,
    pub project_key: ProjectKey,
    pub operation_key: Uuid,
    pub operation: String,
    pub target_digest: String,
    pub binding_digest: Option<String>,
    pub request_digest: String,
    pub origin: EffectOrigin,
    pub effect_class: EffectClass,
    pub result_schema: SchemaIdentity,
}

impl NormalizedIntent {
    pub fn validate(&self) -> Result<(), InputError> {
        validate_uuid("run_id", self.run_id)?;
        validate_uuid("invocation_id", self.invocation_id)?;
        validate_uuid("operation_key", self.operation_key)?;
        validate_text("owner_lineage", &self.owner_lineage, 256)?;
        validate_text("operation", &self.operation, 128)?;
        self.project_key.validate()?;
        validate_digest("target_digest", &self.target_digest)?;
        validate_digest("request_digest", &self.request_digest)?;
        match &self.binding_digest {
            Some(digest) => validate_digest("binding_digest", digest)?,
            None if self.origin == EffectOrigin::Lifecycle
                && self.effect_class == EffectClass::Mutate
                && self.operation == "workspace_open" => {}
            None => {
                return Err(InputError::new(
                    "binding_digest",
                    InputReasonCode::BindingRequired,
                ))
            }
        }
        self.result_schema.validate()
    }

    /// Invocation is provenance, not retry identity. Keep the original invocation.
    pub fn same_operation(&self, other: &Self) -> bool {
        let mut retry = other.clone();
        retry.invocation_id = self.invocation_id;
        self == &retry
    }
}

/// Only bounded summaries enter this journal; no arbitrary JSON or provider bytes.
/// Adapters must redact domain-specific secrets too; generic sanitization is not
/// proof that arbitrary upstream text is safe to persist.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RedactedText(String);

impl RedactedText {
    pub fn new(value: &str) -> Result<Self, InputError> {
        validate_text("redacted_text", value, 512)?;
        let redacted = crate::error_sanitizer::strip_credentials_from_error(value);
        validate_text("redacted_text", &redacted, 512)?;
        Ok(Self(redacted))
    }
}

impl TryFrom<String> for RedactedText {
    type Error = InputError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<RedactedText> for String {
    fn from(value: RedactedText) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectErrorCode {
    CancelledBeforeDispatch,
    TerminalFailure,
    OutcomeUnknown,
    ReconciledNotApplied,
    ReconciledPartial,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoricalPayload {
    Result {
        summary: RedactedText,
    },
    Error {
        code: EffectErrorCode,
        message: RedactedText,
    },
}

/// A journal readback envelope, not the future manifest-generated tool result.
/// The digest is supplied by the domain adapter; this module does not invent a
/// substitute canonical JSON algorithm or derive authority from serialization.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalResult {
    pub schema_version: u32,
    pub schema: SchemaIdentity,
    pub payload: HistoricalPayload,
    pub result_digest: String,
}

impl HistoricalResult {
    pub fn validate(&self, schema: &SchemaIdentity) -> Result<(), InputError> {
        ensure(
            self.schema_version == 1 && &self.schema == schema,
            "outcome_schema",
            InputReasonCode::InvalidSchema,
        )?;
        self.schema.validate()?;
        validate_digest("result_digest", &self.result_digest)
    }

    pub fn require_error(&self, expected: EffectErrorCode) -> Result<(), InputError> {
        ensure(
            matches!(&self.payload, HistoricalPayload::Error { code, .. } if *code == expected),
            "outcome",
            InputReasonCode::InvalidOutcome,
        )
    }

    pub fn require_result(&self) -> Result<(), InputError> {
        ensure(
            matches!(&self.payload, HistoricalPayload::Result { .. }),
            "outcome",
            InputReasonCode::InvalidOutcome,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UncertaintyReason {
    Restart,
    TransportLost,
    PartialEffect,
    AsyncInFlight,
    CancelledAfterDispatch,
}

/// Evidence assertions from a trusted adapter. DB validation is not verification
/// of the referenced evidence and is never an authorization endpoint.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettlementProof {
    pub evidence_ref: String,
    pub active_operation_check_ref: String,
    pub no_operation_in_flight: bool,
}

impl SettlementProof {
    pub fn validate(&self) -> Result<(), InputError> {
        validate_evidence_ref("evidence_ref", &self.evidence_ref)?;
        validate_evidence_ref(
            "active_operation_check_ref",
            &self.active_operation_check_ref,
        )?;
        ensure(
            self.no_operation_in_flight,
            "no_operation_in_flight",
            InputReasonCode::UnsettledOperation,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Completion {
    Succeeded {
        outcome: HistoricalResult,
        proof: SettlementProof,
    },
    Failed {
        outcome: HistoricalResult,
        proof: SettlementProof,
    },
    Unknown {
        reason: UncertaintyReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciliationDisposition {
    Applied,
    NotApplied,
    Partial,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reconciliation {
    pub operator_id: String,
    pub inspected_state: RedactedText,
    pub proof: SettlementProof,
    pub disposition: ReconciliationDisposition,
    pub outcome: HistoricalResult,
}

impl Reconciliation {
    pub fn validate(&self, schema: &SchemaIdentity) -> Result<(), InputError> {
        validate_text("operator_id", &self.operator_id, 256)?;
        self.proof.validate()?;
        self.outcome.validate(schema)?;
        match self.disposition {
            ReconciliationDisposition::Applied => self.outcome.require_result(),
            ReconciliationDisposition::NotApplied => self
                .outcome
                .require_error(EffectErrorCode::ReconciledNotApplied),
            ReconciliationDisposition::Partial => self
                .outcome
                .require_error(EffectErrorCode::ReconciledPartial),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredAttempt {
    pub sequence: i64,
    pub attempt_id: Uuid,
    pub nonce: Uuid,
    pub intent: NormalizedIntent,
    pub state: AttemptState,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub dispatched_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub outcome: Option<HistoricalResult>,
    pub result_digest: Option<String>,
    pub uncertainty_reason: Option<UncertaintyReason>,
    pub settlement_proof: Option<SettlementProof>,
    pub reconciliation: Option<Reconciliation>,
    pub reconciliation_evidence_ref: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptRevision {
    pub attempt_id: Uuid,
    pub revision: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputReasonCode {
    InvalidText,
    InvalidUuid,
    InvalidDigest,
    InvalidProjectKey,
    BindingRequired,
    InvalidSchema,
    InvalidTimestamp,
    InvalidRevision,
    InvalidOutcome,
    InvalidEvidenceReference,
    UnsettledOperation,
    InvalidLimit,
    InvalidCursor,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid {field}: {code:?}")]
pub struct InputError {
    pub field: &'static str,
    pub code: InputReasonCode,
}

impl InputError {
    pub fn new(field: &'static str, code: InputReasonCode) -> Self {
        Self { field, code }
    }
}

fn ensure(ok: bool, field: &'static str, code: InputReasonCode) -> Result<(), InputError> {
    if ok {
        Ok(())
    } else {
        Err(InputError::new(field, code))
    }
}

pub fn validate_text(field: &'static str, value: &str, max_bytes: usize) -> Result<(), InputError> {
    ensure(
        !value.is_empty()
            && value.trim() == value
            && value.len() <= max_bytes
            && !value.chars().any(char::is_control),
        field,
        InputReasonCode::InvalidText,
    )
}

pub fn validate_digest(field: &'static str, value: &str) -> Result<(), InputError> {
    ensure(
        value.len() == 64
            && value
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        field,
        InputReasonCode::InvalidDigest,
    )
}

pub fn validate_uuid(field: &'static str, value: Uuid) -> Result<(), InputError> {
    ensure(
        !value.is_nil() && !value.is_max(),
        field,
        InputReasonCode::InvalidUuid,
    )
}

pub fn validate_revision(revision: i64) -> Result<(), InputError> {
    ensure(
        (0..i64::MAX).contains(&revision),
        "revision",
        InputReasonCode::InvalidRevision,
    )
}

pub fn validate_time(
    now: DateTime<Utc>,
    previous: Option<DateTime<Utc>>,
) -> Result<(), InputError> {
    ensure(
        now.timestamp() >= 0 && previous.is_none_or(|p| now >= p),
        "timestamp",
        InputReasonCode::InvalidTimestamp,
    )
}

pub fn validate_evidence_ref(field: &'static str, value: &str) -> Result<(), InputError> {
    ensure(
        !value.is_empty()
            && value.len() <= 256
            && !value.starts_with('/')
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-/.".contains(&c))
            && !value
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == ".."),
        field,
        InputReasonCode::InvalidEvidenceReference,
    )
}
