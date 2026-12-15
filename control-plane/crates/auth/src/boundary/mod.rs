//! P081 Phase 1: Boundary matrix fixture loading and validation.
//!
//! The boundary matrix fixture (`boundary_matrix_fixture_v1`) is the machine-readable
//! source of truth for which callers may reach which surfaces. It is validated at daemon
//! startup; request paths never read this module's artifacts directly.
//!
//! The embedded last-known-good fixture is built into the binary via `include_str!`.
//! If the deployed fixture is invalid, the daemon loads the embedded fixture and enters
//! `read_only_safe_mode` rather than refusing to start.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The embedded last-known-good fixture, compiled into the binary.
pub const EMBEDDED_FIXTURE_JSON: &str = include_str!("embedded_fixture.json");

// ── Transport enum ───────────────────────────────────────────────────────

const VALID_TRANSPORTS: &[&str] = &[
    "graphql_query",
    "graphql_subscription",
    "graphql_mutation",
    "mcp_initialize",
    "mcp_tools_list",
    "mcp_tools_call",
    "debug_endpoint",
];

// ── CallerClass enum ─────────────────────────────────────────────────────

const VALID_CALLER_CLASSES: &[&str] = &[
    "ui_operator",
    "agent_operator",
    "automation",
    "observer",
    "developer_break_glass",
];

// ── Authoritative record enum ────────────────────────────────────────────

const VALID_AUTHORITATIVE_RECORDS: &[&str] = &[
    "projection_read_model",
    "approval_record",
    "command_journal",
    "audit_log",
    "none",
];

// ── Rollout mode enum ────────────────────────────────────────────────────

const VALID_ROLLOUT_MODES: &[&str] = &["shadow", "enforce", "read_only_safe_mode", "legacy_compat"];

// ── Redaction mode enum ──────────────────────────────────────────────────

const VALID_REDACTION_MODES: &[&str] = &[
    "none",
    "field_null_redacted",
    "drop_resource",
    "actionability_false",
];

// ── Denial reason code enum (deny.reason_code) ───────────────────────────

const VALID_DENIAL_REASON_CODES: &[&str] = &[
    "UNAUTHENTICATED",
    "AMBIGUOUS_CALLER",
    "CAPABILITY_OUT_OF_SCOPE",
    "NON_APPROVAL_MUTATION",
    "APPROVAL_NOT_ACTIONABLE",
    "OBSERVER_SCOPE",
    "BREAK_GLASS_DISABLED",
    "MATRIX_NO_ROW",
    "E_AUDIT_UNAVAILABLE",
    "E_FIXTURE_DIGEST_MISMATCH",
    "SQLITE_CONTENTION_RETRY_EXHAUSTED",
    "IDEMPOTENCY_CONFLICT",
];

// ── Client visibility enum (deny.client_visibility) ──────────────────────
// Extends the denial_reason_code set with HTTP/GraphQL layer codes.

const VALID_CLIENT_VISIBILITY_CODES: &[&str] = &[
    "UNAUTHENTICATED",
    "AMBIGUOUS_CALLER",
    "CAPABILITY_OUT_OF_SCOPE",
    "NON_APPROVAL_MUTATION",
    "APPROVAL_NOT_ACTIONABLE",
    "OBSERVER_SCOPE",
    "BREAK_GLASS_DISABLED",
    "MATRIX_NO_ROW",
    "E_AUDIT_UNAVAILABLE",
    "E_FIXTURE_DIGEST_MISMATCH",
    "SQLITE_CONTENTION_RETRY_EXHAUSTED",
    "IDEMPOTENCY_CONFLICT",
    // HTTP/GraphQL layer codes for denial visibility at the response level.
    "FORBIDDEN",
    "UNAUTHORIZED",
];

// ── Valid enum_casing values ─────────────────────────────────────────────

const VALID_ENUM_CASINGS: &[&str] = &["snake_case", "SCREAMING_SNAKE_CASE"];

// ── Required row IDs (Phase 1 contract) ─────────────────────────────────

const REQUIRED_ROW_IDS: &[(&str, &str)] = &[
    ("p081.ui_operator.graphql_query.read", "graphql_query"),
    (
        "p081.ui_operator.graphql_subscription.subscribe",
        "graphql_subscription",
    ),
    (
        "p081.ui_operator.graphql_mutation.approval_action",
        "graphql_mutation",
    ),
    (
        "p081.agent_operator.mcp_initialize.capability",
        "mcp_initialize",
    ),
    (
        "p081.agent_operator.mcp_tools_list.discovery",
        "mcp_tools_list",
    ),
    (
        "p081.agent_operator.mcp_tools_call.command",
        "mcp_tools_call",
    ),
    ("p081.automation.mcp_tools_list.discovery", "mcp_tools_list"),
    ("p081.automation.mcp_tools_call.command", "mcp_tools_call"),
    (
        "p081.observer.mcp_tools_call.compact_read",
        "mcp_tools_call",
    ),
    (
        "p081.observer.graphql_query.read_only_opt_in",
        "graphql_query",
    ),
    (
        "p081.developer_break_glass.debug_endpoint.disabled",
        "debug_endpoint",
    ),
];

// ── Validation error types ───────────────────────────────────────────────

/// Structured validation error code as defined in the P081 executable boundary contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FixtureErrorCode {
    ESchemaVersion,
    EUnknownField,
    EMissingField,
    EDuplicateRowId,
    EUnknownEnum,
    EInvalidRowId,
    EInvalidActionGrammar,
    EWildcardNotAllowed,
    ERequiredRowMissing,
    ERequiredRowTransportMismatch,
    EDenySideEffectConflict,
    ENullability,
    EFixtureDigestMismatch,
}

impl std::fmt::Display for FixtureErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ESchemaVersion => write!(f, "E_SCHEMA_VERSION"),
            Self::EUnknownField => write!(f, "E_UNKNOWN_FIELD"),
            Self::EMissingField => write!(f, "E_MISSING_FIELD"),
            Self::EDuplicateRowId => write!(f, "E_DUPLICATE_ROW_ID"),
            Self::EUnknownEnum => write!(f, "E_UNKNOWN_ENUM"),
            Self::EInvalidRowId => write!(f, "E_INVALID_ROW_ID"),
            Self::EInvalidActionGrammar => write!(f, "E_INVALID_ACTION_GRAMMAR"),
            Self::EWildcardNotAllowed => write!(f, "E_WILDCARD_NOT_ALLOWED"),
            Self::ERequiredRowMissing => write!(f, "E_REQUIRED_ROW_MISSING"),
            Self::ERequiredRowTransportMismatch => write!(f, "E_REQUIRED_ROW_TRANSPORT_MISMATCH"),
            Self::EDenySideEffectConflict => write!(f, "E_DENY_SIDE_EFFECT_CONFLICT"),
            Self::ENullability => write!(f, "E_NULLABILITY"),
            Self::EFixtureDigestMismatch => write!(f, "E_FIXTURE_DIGEST_MISMATCH"),
        }
    }
}

/// A single validation finding.
#[derive(Debug, Clone)]
pub struct FixtureValidationError {
    pub code: FixtureErrorCode,
    pub context: String,
}

impl std::fmt::Display for FixtureValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.context)
    }
}

/// Outcome of fixture validation.
#[derive(Debug)]
pub struct FixtureValidationResult {
    pub errors: Vec<FixtureValidationError>,
}

impl FixtureValidationResult {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }
}

// ── Fixture types ────────────────────────────────────────────────────────

/// Top-level structure of `boundary_matrix_fixture_v1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryMatrixFixture {
    pub schema_version: u32,
    pub matrix_id: String,
    pub generated_from: String,
    pub enum_casing: String,
    pub rows: Vec<BoundaryMatrixRow>,
}

/// Typed read_model_delta metadata.
/// Replaces serde_json::Value so unknown fields are rejected at parse time (M-003).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadModelDelta {
    #[serde(default)]
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_behavior: Option<String>,
}

/// Typed allow condition placeholder.
/// No conditions are defined in P081 Phase 1-3; non-empty arrays are rejected
/// by validate_fixture. The empty struct with deny_unknown_fields ensures that
/// any object element (e.g. {"type": "..."}) is rejected at parse time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowCondition {}

/// Typed deny side-effect entry.
/// Only "audit_log_row" is a valid side effect on deny paths.
/// deny_unknown_fields ensures unknown properties within side-effect objects
/// are rejected at parse time (M-003).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DenySideEffect {
    #[serde(rename = "type")]
    pub effect_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
}

/// One row in the boundary matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryMatrixRow {
    pub row_id: String,
    pub caller_class: String,
    pub transports: Vec<String>,
    pub actions: Vec<String>,
    pub allow: AllowSpec,
    pub deny: DenySpec,
    pub redaction: RedactionSpec,
    pub authoritative_record: String,
    pub read_model_delta: ReadModelDelta,
    pub required_tests: Vec<String>,
    pub rollout_mode: String,
    pub deprecated_after_phase: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowSpec {
    pub enabled: bool,
    pub wildcard: bool,
    pub conditions: Vec<AllowCondition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DenySpec {
    pub reason_code: String,
    pub side_effects: Vec<DenySideEffect>,
    pub client_visibility: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionSpec {
    pub mode: String,
    pub paths: Vec<String>,
    pub extensions_required: bool,
}

// ── Row ID grammar ───────────────────────────────────────────────────────

/// Validate row_id grammar:
/// `^p081\.[a-z0-9_]+\.(transport_segment)\.[a-z0-9_]+$`
/// Second segment must equal caller_class. Third segment must be a valid transport.
/// All segments must match `[a-z0-9_]+`.
fn validate_row_id_grammar(row_id: &str) -> Result<(String, String), FixtureErrorCode> {
    let parts: Vec<&str> = row_id.split('.').collect();
    if parts.len() != 4 {
        return Err(FixtureErrorCode::EInvalidRowId);
    }
    if parts[0] != "p081" {
        return Err(FixtureErrorCode::EInvalidRowId);
    }
    for part in &parts {
        if part.is_empty()
            || !part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(FixtureErrorCode::EInvalidRowId);
        }
    }
    let caller_class_segment = parts[1];
    let transport_segment = parts[2];
    if !VALID_TRANSPORTS.contains(&transport_segment) {
        return Err(FixtureErrorCode::EInvalidRowId);
    }
    if !VALID_CALLER_CLASSES.contains(&caller_class_segment) {
        return Err(FixtureErrorCode::EInvalidRowId);
    }
    Ok((
        caller_class_segment.to_string(),
        transport_segment.to_string(),
    ))
}

/// Check whether an action string contains a wildcard that would require allow.wildcard=true.
fn is_wildcard_action(action: &str) -> bool {
    action.contains('*')
}

// ── Main validator ───────────────────────────────────────────────────────

/// Validate a parsed `BoundaryMatrixFixture`.
///
/// Returns a `FixtureValidationResult` with all collected errors. Call
/// `result.is_valid()` to check pass/fail.
pub fn validate_fixture(fixture: &BoundaryMatrixFixture) -> FixtureValidationResult {
    use FixtureErrorCode as E;
    let mut errors = Vec::new();
    let mut push = |code: E, context: String| errors.push(FixtureValidationError { code, context });

    if fixture.schema_version != 1 {
        push(
            E::ESchemaVersion,
            format!("expected schema_version 1, got {}", fixture.schema_version),
        );
    }
    if fixture.matrix_id.is_empty() {
        push(E::EMissingField, "matrix_id is empty".into());
    }
    if !VALID_ENUM_CASINGS.contains(&fixture.enum_casing.as_str()) {
        push(
            E::EUnknownEnum,
            format!(
                "unknown enum_casing '{}'; expected one of {:?}",
                fixture.enum_casing, VALID_ENUM_CASINGS
            ),
        );
    }
    if fixture.rows.is_empty() {
        push(E::EMissingField, "rows array is empty".into());
        return FixtureValidationResult { errors };
    }

    let mut seen_row_ids: HashSet<&str> = HashSet::new();
    let mut seen_caller_transport: HashSet<String> = HashSet::new();

    for row in &fixture.rows {
        match validate_row_id_grammar(&row.row_id) {
            Ok((caller_class_from_id, _)) => {
                if caller_class_from_id != row.caller_class {
                    push(
                        E::EInvalidRowId,
                        format!(
                            "row '{}': caller_class segment '{}' does not match caller_class field '{}'",
                            row.row_id, caller_class_from_id, row.caller_class
                        ),
                    );
                }
            }
            Err(code) => push(
                code,
                format!("row '{}': invalid row_id grammar", row.row_id),
            ),
        }
        if !seen_row_ids.insert(row.row_id.as_str()) {
            push(
                E::EDuplicateRowId,
                format!("duplicate row_id: '{}'", row.row_id),
            );
        }
        for transport in &row.transports {
            if !seen_caller_transport.insert(format!("{}:{}", row.caller_class, transport)) {
                push(
                    E::EDuplicateRowId,
                    format!(
                        "row '{}': duplicate caller_class '{}' + transport '{}' combination; split into separate rows or deduplicate",
                        row.row_id, row.caller_class, transport
                    ),
                );
            }
            if !VALID_TRANSPORTS.contains(&transport.as_str()) {
                push(
                    E::EUnknownEnum,
                    format!("row '{}': unknown transport '{}'", row.row_id, transport),
                );
            }
        }
        if row.transports.is_empty() {
            push(
                E::ENullability,
                format!("row '{}': transports must be non-empty", row.row_id),
            );
        }
        if row.actions.is_empty() {
            push(
                E::ENullability,
                format!("row '{}': actions must be non-empty", row.row_id),
            );
        }
        for action in &row.actions {
            if action == "*" {
                push(
                    E::EInvalidActionGrammar,
                    format!(
                        "row '{}': global wildcard '*' is not a valid action",
                        row.row_id
                    ),
                );
            } else if action.chars().any(char::is_whitespace) {
                push(
                    E::EInvalidActionGrammar,
                    format!(
                        "row '{}': action '{}' contains whitespace; use exact action ids (e.g. runs.get) or namespace wildcards (e.g. runs.*)",
                        row.row_id, action
                    ),
                );
            } else if is_wildcard_action(action) {
                if !row.allow.wildcard {
                    push(
                        E::EWildcardNotAllowed,
                        format!(
                            "row '{}': action '{}' uses wildcard but allow.wildcard is false",
                            row.row_id, action
                        ),
                    );
                }
                let prefix = &action[..action.len() - 2];
                if prefix.is_empty()
                    || !prefix
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                {
                    push(
                        E::EInvalidActionGrammar,
                        format!(
                            "row '{}': wildcard action '{}' has an invalid namespace prefix; expected [a-z0-9_]+",
                            row.row_id, action
                        ),
                    );
                }
            }
        }
        for (field, value, allowed) in [
            (
                "caller_class",
                row.caller_class.as_str(),
                VALID_CALLER_CLASSES,
            ),
            (
                "authoritative_record",
                row.authoritative_record.as_str(),
                VALID_AUTHORITATIVE_RECORDS,
            ),
            (
                "rollout_mode",
                row.rollout_mode.as_str(),
                VALID_ROLLOUT_MODES,
            ),
            (
                "deny.reason_code",
                row.deny.reason_code.as_str(),
                VALID_DENIAL_REASON_CODES,
            ),
            (
                "deny.client_visibility",
                row.deny.client_visibility.as_str(),
                VALID_CLIENT_VISIBILITY_CODES,
            ),
            (
                "redaction.mode",
                row.redaction.mode.as_str(),
                VALID_REDACTION_MODES,
            ),
        ] {
            if !allowed.contains(&value) {
                push(
                    E::EUnknownEnum,
                    format!("row '{}': unknown {field} '{value}'", row.row_id),
                );
            }
        }
        if let Some(phase) = row.deprecated_after_phase.filter(|p| !(1..=6).contains(p)) {
            push(
                E::ENullability,
                format!(
                    "row '{}': deprecated_after_phase {phase} is out of range 1..=6",
                    row.row_id
                ),
            );
        }
        if row.required_tests.is_empty() {
            push(
                E::ENullability,
                format!("row '{}': required_tests must be non-empty", row.row_id),
            );
        }
        if !row.allow.conditions.is_empty() {
            push(
                E::ENullability,
                format!(
                    "row '{}': allow.conditions must be empty; conditions are not implemented in P081 Phase 1-3",
                    row.row_id
                ),
            );
        }
        const VALID_SIDE_EFFECT_TYPES: &[&str] = &["audit_log_row"];
        for (idx, effect) in row.deny.side_effects.iter().enumerate() {
            if matches!(
                effect.effect_type.as_str(),
                "command_journal_write" | "approval_settlement"
            ) {
                push(
                    E::EDenySideEffectConflict,
                    format!(
                        "row '{}': deny.side_effects[{idx}] type '{}' is forbidden on deny paths — only allow paths may write command_journal or approval_settlement side effects",
                        row.row_id, effect.effect_type
                    ),
                );
            } else if !VALID_SIDE_EFFECT_TYPES.contains(&effect.effect_type.as_str()) {
                push(
                    E::EUnknownField,
                    format!(
                        "row '{}': deny.side_effects[{idx}] has unknown effect_type '{}'; valid types: {VALID_SIDE_EFFECT_TYPES:?}",
                        row.row_id, effect.effect_type
                    ),
                );
            }
        }
    }

    for &(required_id, required_transport) in REQUIRED_ROW_IDS {
        match fixture.rows.iter().find(|r| r.row_id == required_id) {
            None => push(
                E::ERequiredRowMissing,
                format!("required row '{required_id}' is missing from fixture"),
            ),
            Some(row) if row.transports.len() != 1 || row.transports[0] != required_transport => {
                push(
                    E::ERequiredRowTransportMismatch,
                    format!(
                        "required row '{required_id}': expected single transport ['{required_transport}'], got {:?}",
                        row.transports
                    ),
                );
            }
            Some(_) => {}
        }
    }

    FixtureValidationResult { errors }
}

/// Parse and validate a fixture from a JSON string.
pub fn parse_and_validate(
    json: &str,
) -> Result<(BoundaryMatrixFixture, FixtureValidationResult), String> {
    let fixture: BoundaryMatrixFixture =
        serde_json::from_str(json).map_err(|e| format!("fixture parse error: {e}"))?;
    let result = validate_fixture(&fixture);
    Ok((fixture, result))
}

/// Validate the embedded last-known-good fixture.
///
/// Returns `Err` if the embedded JSON cannot be parsed, or `Ok(result)` with
/// validation findings. Callers (daemon startup) must treat a parse error as a
/// fatal startup condition and enter safe mode or exit cleanly rather than
/// panicking.
pub fn validate_embedded_fixture() -> Result<FixtureValidationResult, String> {
    let (_, result) = parse_and_validate(EMBEDDED_FIXTURE_JSON)?;
    Ok(result)
}

// ── BoundaryPolicy service (P081 Phase 3) ────────────────────────────────

/// Operational mode for the boundary policy service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyMode {
    /// Shadow mode: policy evaluated but not enforced; violations logged only.
    Shadow,
    /// Enforce mode: policy enforced; denied calls are rejected.
    Enforce,
    /// Read-only safe mode: entered when deployed fixture is invalid; the
    /// embedded last-known-good fixture governs and only read-only paths proceed.
    ReadOnlySafeMode,
    /// Legacy compat mode: P081 matrix not yet active; pre-existing P072 guards remain
    /// authoritative. Used for emergency rollback via CHAINWORKS_BOUNDARY_POLICY=legacy.
    LegacyCompat,
}

impl PolicyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            PolicyMode::Shadow => "shadow",
            PolicyMode::Enforce => "enforce",
            PolicyMode::ReadOnlySafeMode => "read_only_safe_mode",
            PolicyMode::LegacyCompat => "legacy_compat",
        }
    }

    /// Parse from the CHAINWORKS_BOUNDARY_POLICY env var value.
    /// Returns None for unrecognized values so callers can default.
    pub fn from_env_value(v: &str) -> Option<Self> {
        match v {
            "shadow" => Some(PolicyMode::Shadow),
            "enforce" => Some(PolicyMode::Enforce),
            "read_only_safe_mode" => Some(PolicyMode::ReadOnlySafeMode),
            "legacy" | "legacy_compat" => Some(PolicyMode::LegacyCompat),
            _ => None,
        }
    }
}

impl std::fmt::Display for PolicyMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The outcome of a boundary policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Transport and caller_class are allowed. `row_id` is the matched matrix row;
    /// callers must inspect `row_id` to apply field-level restrictions (e.g. observer
    /// opt-in redaction) rather than treating all Allow decisions as equivalent.
    Allow { row_id: Option<String> },
    Deny {
        reason_code: String,
        client_visibility: String,
        row_id: Option<String>,
    },
    /// Shadow mode: policy matched but decision is advisory only. Callers in shadow mode
    /// should log the disagreement and fall through to legacy guards rather than deny.
    Shadow {
        matched_decision: Box<PolicyDecision>,
    },
    /// Legacy compat mode: matrix not active; calls pass through to legacy guards.
    LegacyPassthrough,
}

/// P081 Phase 3: Immutable validated boundary policy service.
///
/// One instance is constructed at daemon startup by calling
/// `BoundaryPolicy::from_fixture` or `BoundaryPolicy::from_embedded`. It is
/// then shared (via `Arc`) across GraphQL, MCP, and approval actionability
/// paths. Request paths never reload or re-parse the fixture; only daemon
/// restart rebuilds the service.
#[derive(Debug)]
pub struct BoundaryPolicy {
    fixture: BoundaryMatrixFixture,
    mode: PolicyMode,
    fixture_digest: String,
}

impl BoundaryPolicy {
    /// Construct from the embedded last-known-good fixture in enforce mode.
    pub fn from_embedded() -> Result<Self, String> {
        Self::from_embedded_with_mode(PolicyMode::Enforce)
    }

    /// Construct from the embedded fixture with an explicit mode override.
    pub fn from_embedded_with_mode(mode: PolicyMode) -> Result<Self, String> {
        let (fixture, result) = parse_and_validate(EMBEDDED_FIXTURE_JSON)?;
        if !result.is_valid() {
            return Err(format!(
                "embedded fixture has validation errors: {}",
                result
                    .errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        Ok(Self {
            fixture,
            mode,
            fixture_digest: fixture_digest(EMBEDDED_FIXTURE_JSON),
        })
    }

    /// Construct from a deployed fixture JSON string; falls back to embedded + read_only_safe_mode.
    pub fn from_deployed_or_safe_mode(deployed_json: &str) -> Self {
        Self::from_deployed_or_safe_mode_with_override(deployed_json, PolicyMode::Enforce)
    }

    /// Construct from a deployed fixture JSON string with an explicit mode override.
    pub fn from_deployed_or_safe_mode_with_override(
        deployed_json: &str,
        mode_override: PolicyMode,
    ) -> Self {
        match parse_and_validate(deployed_json) {
            Ok((fixture, result)) if result.is_valid() => Self {
                fixture,
                mode: mode_override,
                fixture_digest: fixture_digest(deployed_json),
            },
            Ok((_, result)) => {
                tracing::warn!(
                    error_count = result.errors.len(),
                    "Deployed boundary fixture invalid; entering read_only_safe_mode with embedded fixture"
                );
                Self::embedded_safe_mode()
            }
            Err(e) => {
                tracing::warn!(
                    err = %e,
                    "Deployed boundary fixture failed to parse; entering read_only_safe_mode with embedded fixture"
                );
                Self::embedded_safe_mode()
            }
        }
    }

    fn embedded_safe_mode() -> Self {
        let (fixture, _) = parse_and_validate(EMBEDDED_FIXTURE_JSON)
            .expect("embedded fixture must always be parseable");
        let digest = fixture_digest(EMBEDDED_FIXTURE_JSON);
        Self {
            fixture,
            mode: PolicyMode::ReadOnlySafeMode,
            fixture_digest: digest,
        }
    }

    /// Current policy mode.
    pub fn mode(&self) -> &PolicyMode {
        &self.mode
    }

    /// SHA-256 digest of the fixture JSON used to construct this policy.
    pub fn fixture_digest(&self) -> &str {
        &self.fixture_digest
    }

    /// Evaluate whether a caller with the given class may perform `action` via `transport`.
    ///
    /// `action` is the specific operation being attempted (e.g. `"approveApproval"`,
    /// `"tools/list"`, `"initialize"`, a tool name). Pass `None` when checking only at the
    /// transport level (e.g. general subscription guard).
    ///
    /// - `LegacyCompat`: always returns `LegacyPassthrough`; legacy guards stay authoritative.
    /// - `Shadow`: evaluates the matrix but wraps the decision in `Shadow{..}` so callers
    ///   log the result without enforcing it.
    /// - `ReadOnlySafeMode`: state-changing transports are denied for all callers.
    /// - `Enforce`: matrix decision is authoritative.
    pub fn evaluate(
        &self,
        caller_class: &str,
        transport: &str,
        action: Option<&str>,
    ) -> PolicyDecision {
        if self.mode == PolicyMode::LegacyCompat {
            return PolicyDecision::LegacyPassthrough;
        }

        if self.mode == PolicyMode::ReadOnlySafeMode {
            // P081 startup_safety: deny all state-changing transports.
            // GraphQL mutations and MCP tool calls are denied; bounded diagnostic
            // MCP reads remain available so operators can see why safe mode is active.
            if transport == "mcp_tools_call"
                && matches!(
                    action,
                    Some("runtime.health" | "boundary.runtime.get" | "operator.alerts.list")
                )
            {
                return PolicyDecision::Allow {
                    row_id: Some("p081.safe_mode.mcp_diagnostic_read".into()),
                };
            }
            if transport == "graphql_mutation" || transport == "mcp_tools_call" {
                return PolicyDecision::Deny {
                    reason_code: "E_FIXTURE_DIGEST_MISMATCH".into(),
                    client_visibility: "FORBIDDEN".into(),
                    row_id: None,
                };
            }
        }

        let row = self.fixture.rows.iter().find(|r| {
            r.caller_class == caller_class && r.transports.contains(&transport.to_string())
        });

        let decision = match row {
            Some(r) if r.allow.enabled => {
                if action.is_none()
                    && r.caller_class == "observer"
                    && r.transports.iter().any(|t| t == "graphql_query")
                    && r.actions.iter().any(|a| a == "graphql.read_only")
                {
                    PolicyDecision::Deny {
                        reason_code: "OBSERVER_SCOPE".into(),
                        client_visibility: r.deny.client_visibility.clone(),
                        row_id: Some(r.row_id.clone()),
                    }
                } else if let Some(act) = action {
                    let action_allowed = r.actions.iter().any(|a| {
                        a == act
                            || (r.allow.wildcard
                                && a.strip_suffix(".*")
                                    .is_some_and(|p| act.starts_with(&format!("{p}."))))
                    });
                    if action_allowed {
                        PolicyDecision::Allow {
                            row_id: Some(r.row_id.clone()),
                        }
                    } else {
                        PolicyDecision::Deny {
                            reason_code: "CAPABILITY_OUT_OF_SCOPE".into(),
                            client_visibility: r.deny.client_visibility.clone(),
                            row_id: Some(r.row_id.clone()),
                        }
                    }
                } else {
                    PolicyDecision::Allow {
                        row_id: Some(r.row_id.clone()),
                    }
                }
            }
            Some(r) => PolicyDecision::Deny {
                reason_code: r.deny.reason_code.clone(),
                client_visibility: r.deny.client_visibility.clone(),
                row_id: Some(r.row_id.clone()),
            },
            None => PolicyDecision::Deny {
                reason_code: "MATRIX_NO_ROW".into(),
                client_visibility: "FORBIDDEN".into(),
                row_id: None,
            },
        };

        if self.mode == PolicyMode::Shadow {
            PolicyDecision::Shadow {
                matched_decision: Box::new(decision),
            }
        } else {
            decision
        }
    }
}

/// Compute a short hex digest of a fixture JSON string for identity tracking.
fn fixture_digest(json: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(json.as_bytes());
    format!("{:x}", hash)[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn sample_row() -> Value {
        json!({
            "row_id": "p081.ui_operator.graphql_query.read",
            "caller_class": "ui_operator",
            "transports": ["graphql_query"],
            "actions": ["runs.get"],
            "allow": {"enabled": true, "wildcard": false, "conditions": []},
            "deny": {"reason_code": "UNAUTHENTICATED", "side_effects": [], "client_visibility": "UNAUTHENTICATED"},
            "redaction": {"mode": "none", "paths": [], "extensions_required": false},
            "authoritative_record": "projection_read_model",
            "read_model_delta": {},
            "required_tests": ["query_allow"],
            "rollout_mode": "shadow",
            "deprecated_after_phase": null
        })
    }

    fn fixture_with_rows(rows: Vec<Value>) -> Value {
        json!({
            "schema_version": 1,
            "matrix_id": "test",
            "generated_from": "test",
            "enum_casing": "snake_case",
            "rows": rows
        })
    }

    fn validate_row(mutate: impl FnOnce(&mut Value)) -> FixtureValidationResult {
        let mut row = sample_row();
        mutate(&mut row);
        parse_and_validate(&fixture_with_rows(vec![row]).to_string())
            .unwrap()
            .1
    }

    fn parse_row(
        mutate: impl FnOnce(&mut Value),
    ) -> Result<(BoundaryMatrixFixture, FixtureValidationResult), String> {
        let mut row = sample_row();
        mutate(&mut row);
        parse_and_validate(&fixture_with_rows(vec![row]).to_string())
    }

    fn has_err(res: &FixtureValidationResult, code: FixtureErrorCode, needle: &str) -> bool {
        res.errors
            .iter()
            .any(|e| e.code == code && (needle.is_empty() || e.context.contains(needle)))
    }

    #[test]
    fn embedded_fixture_is_valid() {
        let result = validate_embedded_fixture().expect("embedded fixture must be valid JSON");
        assert!(result.is_valid(), "errors: {:?}", result.errors);
    }

    #[test]
    fn all_required_rows_present_in_embedded_fixture() {
        let (fixture, _) = parse_and_validate(EMBEDDED_FIXTURE_JSON).unwrap();
        for &(required_id, _) in REQUIRED_ROW_IDS {
            assert!(
                fixture.rows.iter().any(|r| r.row_id == required_id),
                "missing required row '{required_id}'"
            );
        }
    }

    #[test]
    fn rejects_unknown_top_level_field() {
        let mut f = fixture_with_rows(vec![]);
        f["extra_top_level_field"] = json!("bad");
        assert!(parse_and_validate(&f.to_string()).is_err());
    }

    #[test]
    fn rejects_unknown_field_in_allow_spec() {
        assert!(parse_row(|r| r["allow"]["bypass"] = json!(true)).is_err());
    }

    #[test]
    fn rejects_unknown_field_in_redaction_spec() {
        assert!(parse_row(|r| {
            r["row_id"] = json!("p081.observer.graphql_query.read_only_opt_in");
            r["caller_class"] = json!("observer");
            r["redaction"] = json!({"mode": "field_null_redacted", "paths": ["$.secret"], "extensions_required": true, "extra": "bad"});
        })
        .is_err());
    }

    #[test]
    fn rejects_unknown_field_in_row() {
        assert!(parse_row(|r| r["unknown_row_field"] = json!("bad")).is_err());
    }

    #[test]
    fn rejects_unknown_schema_version() {
        let mut f = fixture_with_rows(vec![]);
        f["schema_version"] = json!(99);
        let (_, res) = parse_and_validate(&f.to_string()).unwrap();
        assert!(has_err(&res, FixtureErrorCode::ESchemaVersion, ""));
    }

    #[test]
    fn rejects_duplicate_row_ids() {
        let (_, res) =
            parse_and_validate(&fixture_with_rows(vec![sample_row(), sample_row()]).to_string())
                .unwrap();
        assert!(has_err(&res, FixtureErrorCode::EDuplicateRowId, ""));
    }

    #[test]
    fn rejects_unknown_transport_enum() {
        let res = validate_row(|r| r["transports"] = json!(["graphql_query_or_subscription"]));
        assert!(has_err(&res, FixtureErrorCode::EUnknownEnum, ""));
    }

    #[test]
    fn rejects_wildcard_action_without_flag() {
        let res = validate_row(|r| {
            r["row_id"] = json!("p081.agent_operator.mcp_tools_call.command");
            r["caller_class"] = json!("agent_operator");
            r["transports"] = json!(["mcp_tools_call"]);
            r["actions"] = json!(["runs.*"]);
        });
        assert!(has_err(&res, FixtureErrorCode::EWildcardNotAllowed, ""));
    }

    #[test]
    fn rejects_invalid_row_id_grammar() {
        let res = validate_row(|r| {
            r["row_id"] = json!("p081.observer.compact_read.read_only");
            r["caller_class"] = json!("observer");
            r["transports"] = json!(["mcp_tools_call"]);
            r["actions"] = json!(["read-only compact diagnostics"]);
        });
        assert!(has_err(&res, FixtureErrorCode::EInvalidRowId, ""));
    }

    #[test]
    fn rejects_missing_required_row() {
        let res = validate_row(|_| {});
        let missing = res
            .errors
            .iter()
            .filter(|e| e.code == FixtureErrorCode::ERequiredRowMissing)
            .count();
        assert!(
            missing >= 10,
            "expected >=10 missing-row errors, got {missing}"
        );
    }

    #[test]
    fn rejects_required_row_combined_transports() {
        let res =
            validate_row(|r| r["transports"] = json!(["graphql_query", "graphql_subscription"]));
        assert!(has_err(
            &res,
            FixtureErrorCode::ERequiredRowTransportMismatch,
            ""
        ));
    }

    #[test]
    fn rejects_deny_side_effects_with_command_journal_write() {
        let res = validate_row(|r| {
            r["allow"]["enabled"] = json!(false);
            r["deny"]["side_effects"] = json!([{"type": "command_journal_write"}]);
            r["read_model_delta"] = json!({"scope": "test"});
        });
        assert!(has_err(&res, FixtureErrorCode::EDenySideEffectConflict, ""));
    }

    #[test]
    fn rejects_deny_side_effects_with_approval_settlement() {
        let res = validate_row(|r| {
            r["row_id"] = json!("p081.ui_operator.graphql_mutation.approval_action");
            r["transports"] = json!(["graphql_mutation"]);
            r["actions"] = json!(["approveApproval"]);
            r["allow"]["enabled"] = json!(false);
            r["deny"] = json!({"reason_code": "NON_APPROVAL_MUTATION", "side_effects": [{"type": "approval_settlement"}], "client_visibility": "NON_APPROVAL_MUTATION"});
            r["authoritative_record"] = json!("approval_record");
        });
        assert!(has_err(&res, FixtureErrorCode::EDenySideEffectConflict, ""));
    }

    #[test]
    fn allows_deny_side_effects_with_audit_log_row() {
        let res = validate_row(|r| {
            r["row_id"] = json!("p081.developer_break_glass.debug_endpoint.disabled");
            r["caller_class"] = json!("developer_break_glass");
            r["transports"] = json!(["debug_endpoint"]);
            r["actions"] = json!(["debug.preflight"]);
            r["allow"]["enabled"] = json!(false);
            r["deny"] = json!({"reason_code": "BREAK_GLASS_DISABLED", "side_effects": [{"type": "audit_log_row", "event_type": "developer_break_glass_disabled"}], "client_visibility": "BREAK_GLASS_DISABLED"});
            r["authoritative_record"] = json!("audit_log");
        });
        assert!(!has_err(
            &res,
            FixtureErrorCode::EDenySideEffectConflict,
            ""
        ));
    }

    #[test]
    fn rejects_deny_side_effects_with_unknown_effect_type() {
        let res = validate_row(|r| {
            r["allow"]["enabled"] = json!(false);
            r["deny"]["side_effects"] = json!([{"type": "unknown_future_effect"}]);
        });
        assert!(has_err(
            &res,
            FixtureErrorCode::EUnknownField,
            "unknown_future_effect"
        ));
    }

    #[test]
    fn rejects_deny_side_effect_with_unknown_nested_field() {
        assert!(parse_row(|r| {
            r["deny"]["side_effects"] =
                json!([{"type": "audit_log_row", "event_type": "x", "unknown_extra": "bad"}]);
        })
        .is_err());
    }

    #[test]
    fn rejects_read_model_delta_with_unknown_field() {
        assert!(parse_row(|r| {
            r["read_model_delta"] =
                json!({"scope": "test", "deny_behavior": "ok", "unknown_key": "bad"});
        })
        .is_err());
    }

    #[test]
    fn rejects_unknown_deny_reason_code() {
        let res = validate_row(|r| r["deny"]["reason_code"] = json!("INVALID_REASON_CODE"));
        assert!(has_err(
            &res,
            FixtureErrorCode::EUnknownEnum,
            "deny.reason_code"
        ));
    }

    #[test]
    fn rejects_unknown_client_visibility() {
        let res = validate_row(|r| r["deny"]["client_visibility"] = json!("NOT_A_REAL_CODE"));
        assert!(has_err(
            &res,
            FixtureErrorCode::EUnknownEnum,
            "deny.client_visibility"
        ));
    }

    #[test]
    fn rejects_unknown_enum_casing() {
        let mut f = fixture_with_rows(vec![]);
        f["enum_casing"] = json!("camelCase");
        let (_, res) = parse_and_validate(&f.to_string()).unwrap();
        assert!(has_err(&res, FixtureErrorCode::EUnknownEnum, "enum_casing"));
    }

    #[test]
    fn rejects_deprecated_after_phase_out_of_range() {
        let res = validate_row(|r| r["deprecated_after_phase"] = json!(99));
        assert!(has_err(
            &res,
            FixtureErrorCode::ENullability,
            "deprecated_after_phase"
        ));
    }

    #[test]
    fn accepts_deprecated_after_phase_in_range() {
        let res = validate_row(|r| r["deprecated_after_phase"] = json!(6));
        assert!(!has_err(
            &res,
            FixtureErrorCode::ENullability,
            "deprecated_after_phase"
        ));
    }

    #[test]
    fn policy_mode_from_env_value_parses_known_values() {
        for (raw, expected) in [
            ("shadow", Some(PolicyMode::Shadow)),
            ("enforce", Some(PolicyMode::Enforce)),
            ("read_only_safe_mode", Some(PolicyMode::ReadOnlySafeMode)),
            ("legacy", Some(PolicyMode::LegacyCompat)),
            ("legacy_compat", Some(PolicyMode::LegacyCompat)),
            ("unknown", None),
            ("", None),
        ] {
            assert_eq!(PolicyMode::from_env_value(raw), expected);
        }
    }

    #[test]
    fn policy_mode_as_str_covers_all_variants() {
        for (mode, s) in [
            (PolicyMode::Shadow, "shadow"),
            (PolicyMode::Enforce, "enforce"),
            (PolicyMode::ReadOnlySafeMode, "read_only_safe_mode"),
            (PolicyMode::LegacyCompat, "legacy_compat"),
        ] {
            assert_eq!(mode.as_str(), s);
        }
    }

    #[test]
    fn legacy_compat_mode_returns_passthrough_for_all_callers() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::LegacyCompat).unwrap();
        for caller in VALID_CALLER_CLASSES {
            for transport in [
                "graphql_query",
                "graphql_mutation",
                "mcp_tools_call",
                "mcp_initialize",
            ] {
                assert_eq!(
                    policy.evaluate(caller, transport, None),
                    PolicyDecision::LegacyPassthrough
                );
            }
        }
    }

    #[test]
    fn shadow_mode_wraps_allow_decision() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Shadow).unwrap();
        assert!(matches!(
            policy.evaluate("ui_operator", "graphql_query", None),
            PolicyDecision::Shadow { matched_decision } if matches!(*matched_decision, PolicyDecision::Allow { .. })
        ));
    }

    #[test]
    fn shadow_mode_wraps_deny_decision() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Shadow).unwrap();
        assert!(matches!(
            policy.evaluate("observer", "graphql_mutation", None),
            PolicyDecision::Shadow { matched_decision } if matches!(*matched_decision, PolicyDecision::Deny { .. })
        ));
    }

    #[test]
    fn from_embedded_with_mode_respects_mode() {
        assert_eq!(
            BoundaryPolicy::from_embedded_with_mode(PolicyMode::Shadow)
                .unwrap()
                .mode(),
            &PolicyMode::Shadow
        );
        assert_eq!(
            BoundaryPolicy::from_embedded_with_mode(PolicyMode::LegacyCompat)
                .unwrap()
                .mode(),
            &PolicyMode::LegacyCompat
        );
    }

    #[test]
    fn safe_mode_denies_mutations_regardless_of_caller() {
        let policy = BoundaryPolicy::from_deployed_or_safe_mode("invalid json");
        assert_eq!(policy.mode(), &PolicyMode::ReadOnlySafeMode);
        assert!(matches!(
            policy.evaluate("ui_operator", "graphql_mutation", None),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.evaluate("ui_operator", "graphql_query", None),
            PolicyDecision::Allow { .. }
        ));
    }

    #[test]
    fn rejects_action_with_whitespace() {
        let res = validate_row(|r| {
            r["actions"] = json!(["operator-class MCP commands scoped by surface_policies.mcp"]);
        });
        assert!(has_err(&res, FixtureErrorCode::EInvalidActionGrammar, ""));
    }

    #[test]
    fn enforce_mode_wildcard_matches_namespace_prefixed_tools() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        for tool in ["runs.list", "approvals.list", "effects.reconcile"] {
            assert!(matches!(
                policy.evaluate("agent_operator", "mcp_tools_call", Some(tool)),
                PolicyDecision::Allow { .. }
            ));
        }
    }

    #[test]
    fn enforce_mode_wildcard_denies_unmatched_namespace() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        assert!(matches!(
            policy.evaluate("agent_operator", "mcp_tools_call", Some("graphql.mutation")),
            PolicyDecision::Deny { ref reason_code, .. } if reason_code == "CAPABILITY_OUT_OF_SCOPE"
        ));
    }

    #[test]
    fn observer_denied_for_mutating_mcp_actions() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        for mutating in [
            "approvals.resolve",
            "runs.cancel",
            "effects.reconcile_evidence_orphans",
            "storage.reconcile_evidence_orphans",
            "effects.trigger",
            "runs.create",
        ] {
            assert!(matches!(
                policy.evaluate("observer", "mcp_tools_call", Some(mutating)),
                PolicyDecision::Deny { .. }
            ));
        }
    }

    #[test]
    fn observer_allowed_for_explicit_read_only_actions() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        for read_only in [
            "runtime.health",
            "runs.list",
            "runs.get",
            "approvals.list",
            "approvals.get",
            "stages.list",
            "stages.get",
            "artifacts.list",
            "artifacts.get",
            "reports.list",
            "reports.get",
            "steward.status",
        ] {
            assert!(matches!(
                policy.evaluate("observer", "mcp_tools_call", Some(read_only)),
                PolicyDecision::Allow { .. }
            ));
        }
    }

    #[test]
    fn observer_denied_for_graphql_mutation() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        assert!(matches!(
            policy.evaluate("observer", "graphql_mutation", Some("approveApproval")),
            PolicyDecision::Deny { ref reason_code, .. } if reason_code == "MATRIX_NO_ROW"
        ));
    }

    #[test]
    fn observer_graphql_query_requires_explicit_read_only_opt_in() {
        let policy = BoundaryPolicy::from_embedded_with_mode(PolicyMode::Enforce).unwrap();
        assert!(matches!(
            policy.evaluate("observer", "graphql_query", None),
            PolicyDecision::Deny { ref reason_code, .. } if reason_code == "OBSERVER_SCOPE"
        ));
        assert!(matches!(
            policy.evaluate("observer", "graphql_query", Some("graphql.read_only")),
            PolicyDecision::Allow { ref row_id } if row_id.as_deref() == Some("p081.observer.graphql_query.read_only_opt_in")
        ));
    }

    #[test]
    fn safe_mode_denies_state_changing_mcp_tools_call_but_allows_diagnostics() {
        let policy = BoundaryPolicy::from_deployed_or_safe_mode("invalid json");
        assert_eq!(policy.mode(), &PolicyMode::ReadOnlySafeMode);
        assert!(matches!(
            policy.evaluate("ui_operator", "graphql_mutation", None),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.evaluate("observer", "mcp_tools_call", Some("runs.list")),
            PolicyDecision::Deny { ref reason_code, .. } if reason_code == "E_FIXTURE_DIGEST_MISMATCH"
        ));
        assert!(matches!(
            policy.evaluate(
                "agent_operator",
                "mcp_tools_call",
                Some("operator.alerts.list")
            ),
            PolicyDecision::Allow { .. }
        ));
        assert!(!matches!(
            policy.evaluate("ui_operator", "graphql_query", None),
            PolicyDecision::Deny { ref reason_code, .. } if reason_code == "E_FIXTURE_DIGEST_MISMATCH"
        ));
    }
}
