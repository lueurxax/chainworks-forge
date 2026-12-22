//! P075 EvidenceSpoolRef repository.
//!
//! Manages compact metadata pointers for evidence files written to the local filesystem.
//! Raw evidence bytes live in files; this repository stores only metadata (path, checksum,
//! size, kind, ownership) as Class C write targets through DbWriter (Phase 2+).
//!
//! # Phase 1
//!
//! The migration, types, and basic insert/query are present. DbWriter routing is
//! wired in Phase 2 (operation_name: "p075_evidence_spool_ref_insert").
//!
//! # File-before-metadata ordering
//!
//! Callers must complete: write → checksum → fsync(file) → atomic rename →
//! fsync(parent_dir) **before** calling `insert`. This makes metadata-without-bytes
//! impossible by construction (P075 §architecture.evidence_spooling.file_ordering).
//!
//! # Path rules
//!
//! `relative_path` must be relative to the artifact_root:
//! - No absolute paths.
//! - No `..` traversal segments.
//! - No empty path segments.
//! - Normalized to forward slashes.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Row, Postgres, PgPool, Transaction};

use crate::write_class::{ReplayPolicy, WriteClass, WriteLane, WriteOperation, WriteResult};
use crate::writer::begin_registered_immediate_transaction;
use crate::writer::DbWriter;

// P075-LOW-005: field length caps applied at validate_spool_ref_fields.
const MAX_ID_LEN: usize = 256;
const MAX_CHECKSUM_LEN: usize = 256;
const MAX_CONTENT_TYPE_LEN: usize = 1024;
const MAX_PRODUCER_OPERATION_LEN: usize = 1024;
// P075-SEC-001: pre-parse size cap for summary_json (must be checked BEFORE serde_json::from_str).
const MAX_SUMMARY_JSON_LEN: usize = 8192;
// P075-SEC-001: max length for relative_path (mirrors SQL CHECK added in migration 041).
pub const MAX_RELATIVE_PATH_LEN: usize = 2048;
// P075-SEC-001: max length for producer-supplied identity fields.
const MAX_IDENTITY_FIELD_LEN: usize = 512;

/// Evidence kind enum matching the `kind` CHECK constraint in the migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvidenceKind {
    Transcript,
    ToolTrace,
    Stdout,
    Stderr,
    Receipt,
    RuntimeEvent,
    ModelDelta,
    DeliveryReadback,
}

impl EvidenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::ToolTrace => "tool_trace",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Receipt => "receipt",
            Self::RuntimeEvent => "runtime_event",
            Self::ModelDelta => "model_delta",
            Self::DeliveryReadback => "delivery_readback",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "transcript" => Some(Self::Transcript),
            "tool_trace" => Some(Self::ToolTrace),
            "stdout" => Some(Self::Stdout),
            "stderr" => Some(Self::Stderr),
            "receipt" => Some(Self::Receipt),
            "runtime_event" => Some(Self::RuntimeEvent),
            "model_delta" => Some(Self::ModelDelta),
            "delivery_readback" => Some(Self::DeliveryReadback),
            _ => None,
        }
    }
}

/// Reader status for an EvidenceSpoolRef.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSpoolRefStatus {
    /// File present, checksum matches, readable.
    Available,
    /// Run predates P075; no spool metadata expected.
    LegacyAbsent,
    /// Metadata row exists but file is absent.
    MissingFile,
    /// File present but checksum does not match.
    ChecksumMismatch,
    /// File recovered by startup orphan sweep; metadata backfilled.
    RecoveredOrphan,
    /// Terminal-run file scheduled for deletion after grace period.
    PendingDelete,
}

impl EvidenceSpoolRefStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::LegacyAbsent => "legacy_absent",
            Self::MissingFile => "missing_file",
            Self::ChecksumMismatch => "checksum_mismatch",
            Self::RecoveredOrphan => "recovered_orphan",
            Self::PendingDelete => "pending_delete",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "available" => Some(Self::Available),
            "legacy_absent" => Some(Self::LegacyAbsent),
            "missing_file" => Some(Self::MissingFile),
            "checksum_mismatch" => Some(Self::ChecksumMismatch),
            "recovered_orphan" => Some(Self::RecoveredOrphan),
            "pending_delete" => Some(Self::PendingDelete),
            _ => None,
        }
    }
}

/// Compact metadata pointer for a single evidence file.
#[derive(Debug, Clone)]
pub struct EvidenceSpoolRef {
    pub id: String,
    pub metadata_version: i64,
    pub run_id: String,
    pub stage_execution_id: Option<String>,
    pub stage_id: Option<String>,
    pub agent_execution_id: Option<String>,
    pub agent_id: Option<String>,
    pub kind: EvidenceKind,
    /// Path relative to artifact_root. Forward-slash normalized.
    pub relative_path: String,
    pub size_bytes: i64,
    pub checksum_algorithm: String,
    pub checksum: String,
    pub producer_operation: String,
    pub content_type: Option<String>,
    /// Bounded summary JSON (max 8192 bytes). Must not contain raw evidence bytes.
    pub summary_json: Option<String>,
    pub created_at: DateTime<Utc>,
    pub status: EvidenceSpoolRefStatus,
}

/// Returns a safe, non-revealing representation of a path for error messages.
///
/// P075-LOW-003: do not emit raw relative_path values in error messages — they may
/// contain user-controlled data. Use this redacted form in all error message formats.
pub fn redact_path(path: &str) -> String {
    format!("<path:{}_chars>", path.len())
}

/// Validate that `relative_path` is owned by the given `run_id`.
///
/// SEC-P075-001: a producer must not be able to write or register evidence under
/// another run's path tree. The canonical path layout is:
/// `evidence/runs/{run_id}/stages/{stage_id}/agents/{agent_id}/{kind}/...`
///
/// This function enforces that `relative_path` starts with
/// `evidence/runs/{run_id}/`, binding the metadata row to its run at insert time.
pub fn validate_path_ownership(relative_path: &str, run_id: &str) -> Result<()> {
    // Build the expected prefix from the run_id so that a path for a different run
    // (e.g. evidence/runs/other-run/...) is always rejected.
    let expected_prefix = format!("evidence/runs/{}/", run_id);
    if !relative_path.starts_with(expected_prefix.as_str()) {
        bail!(
            "relative_path must be under evidence/runs/{{run_id}}/... for this run \
             (run_id_len={}, path={})",
            run_id.len(),
            redact_path(relative_path)
        );
    }
    Ok(())
}

/// Reject NUL bytes and ASCII control characters in a metadata string field.
///
/// P075-SEC-MED-004: all producer-supplied metadata strings must be free of control
/// characters to prevent log injection and canonical SQLite metadata pollution.
fn validate_no_control_chars(val: &str, field_name: &'static str) -> Result<()> {
    if val.bytes().any(|b| b < 0x20 || b == 0x7f) {
        bail!("{field_name} contains NUL or control characters");
    }
    Ok(())
}

/// Enforce sha256 checksum format: exactly 64 lowercase hex digits.
///
/// P075-SEC-MED-004: strict format enforcement prevents forged or malformed checksums
/// from entering canonical metadata and later surfacing through diagnostics or exports.
fn validate_sha256_checksum_format(checksum: &str) -> Result<()> {
    if checksum.len() != 64 {
        bail!(
            "sha256 checksum must be exactly 64 hex characters, got {}",
            checksum.len()
        );
    }
    if !checksum
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        bail!("sha256 checksum must contain only lowercase hex digits (0-9, a-f)");
    }
    Ok(())
}

/// Enforce registry-style token format for producer_operation.
///
/// P075-SEC-MED-004: producer_operation must be a safe ASCII token to prevent
/// log injection when operation names are interpolated into structured log fields.
/// Allowed characters: ASCII letters, digits, underscores, dots, and hyphens.
fn validate_producer_operation_format(op: &str) -> Result<()> {
    if op.is_empty() {
        bail!("producer_operation must not be empty");
    }
    if !op
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
    {
        bail!(
            "producer_operation must be a registry-style token \
             (ASCII letters, digits, underscores, dots, or hyphens)"
        );
    }
    Ok(())
}

/// Validate and re-serialize `summary_json` to its canonical form.
///
/// P075-SEC-HIGH-001: The producer-supplied summary_json string may contain duplicate
/// keys (e.g. `{"line_count":1,"line_count":"<raw transcript>"}`). `serde_json::Map`
/// deduplicates keys by keeping the last value, but the *original string* is what gets
/// persisted if we only validate the parsed Map. This function returns the re-serialized
/// form of the validated Map so that duplicate-key smuggling is neutralised at the
/// persistence boundary.
///
/// Steps: size check → JSON parse with fixed non-revealing errors → allowlist
/// validation → re-serialize.
pub fn canonicalize_summary_json(summary: &str) -> Result<String> {
    if summary.len() > MAX_SUMMARY_JSON_LEN {
        bail!(
            "summary_json exceeds maximum length of {} bytes",
            MAX_SUMMARY_JSON_LEN
        );
    }
    let value: serde_json::Value = serde_json::from_str(summary)
        .map_err(|_| anyhow::anyhow!("summary_json must be a valid JSON object"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("summary_json must be a valid JSON object"))?;
    validate_summary_json_content(&obj).context("summary_json schema violation")?;
    serde_json::to_string(&obj).context("re-serialize summary_json to canonical form")
}

/// Validate string field lengths and summary_json shape for an EvidenceSpoolRef.
///
/// P075-LOW-005: enforce modest length caps before insertion so runaway producers
/// cannot write arbitrarily large metadata strings.
/// P075-SEC-001: check summary_json byte length BEFORE serde_json::from_str to avoid
/// unnecessary allocation and parsing of oversized producer-controlled strings.
/// P075-LOW-002: validate summary_json as a JSON object, not merely length-bounded.
/// P075-SEC-MED-004: reject control characters in all metadata string fields; enforce
/// sha256 checksum format and registry-style producer_operation token.
pub fn validate_spool_ref_fields(spool_ref: &EvidenceSpoolRef) -> Result<()> {
    if spool_ref.id.len() > MAX_ID_LEN {
        bail!("id exceeds maximum length of {} bytes", MAX_ID_LEN);
    }
    if spool_ref.checksum.len() > MAX_CHECKSUM_LEN {
        bail!(
            "checksum exceeds maximum length of {} bytes",
            MAX_CHECKSUM_LEN
        );
    }
    if let Some(ref ct) = spool_ref.content_type {
        if ct.len() > MAX_CONTENT_TYPE_LEN {
            bail!(
                "content_type exceeds maximum length of {} bytes",
                MAX_CONTENT_TYPE_LEN
            );
        }
    }
    if spool_ref.producer_operation.len() > MAX_PRODUCER_OPERATION_LEN {
        bail!(
            "producer_operation exceeds maximum length of {} bytes",
            MAX_PRODUCER_OPERATION_LEN
        );
    }
    // P075-SEC-001: check byte length of producer-supplied identity fields.
    if spool_ref.run_id.len() > MAX_IDENTITY_FIELD_LEN {
        bail!(
            "run_id exceeds maximum length of {} bytes",
            MAX_IDENTITY_FIELD_LEN
        );
    }
    if let Some(ref v) = spool_ref.stage_execution_id {
        if v.len() > MAX_IDENTITY_FIELD_LEN {
            bail!(
                "stage_execution_id exceeds maximum length of {} bytes",
                MAX_IDENTITY_FIELD_LEN
            );
        }
    }
    if let Some(ref v) = spool_ref.stage_id {
        if v.len() > MAX_IDENTITY_FIELD_LEN {
            bail!(
                "stage_id exceeds maximum length of {} bytes",
                MAX_IDENTITY_FIELD_LEN
            );
        }
    }
    if let Some(ref v) = spool_ref.agent_execution_id {
        if v.len() > MAX_IDENTITY_FIELD_LEN {
            bail!(
                "agent_execution_id exceeds maximum length of {} bytes",
                MAX_IDENTITY_FIELD_LEN
            );
        }
    }
    if let Some(ref v) = spool_ref.agent_id {
        if v.len() > MAX_IDENTITY_FIELD_LEN {
            bail!(
                "agent_id exceeds maximum length of {} bytes",
                MAX_IDENTITY_FIELD_LEN
            );
        }
    }

    // SEC-P075-001: bind relative_path to run_id at insert time to prevent cross-run
    // evidence registration. Must be checked AFTER the basic validate_relative_path call
    // that rejects empty/traversal/absolute paths.
    validate_path_ownership(&spool_ref.relative_path, &spool_ref.run_id)
        .context("validate relative_path ownership for run")?;

    // P075-SEC-MED-004: reject NUL and ASCII control characters in all metadata strings.
    validate_no_control_chars(&spool_ref.id, "id")?;
    validate_no_control_chars(&spool_ref.run_id, "run_id")?;
    if let Some(ref v) = spool_ref.stage_execution_id {
        validate_no_control_chars(v, "stage_execution_id")?;
    }
    if let Some(ref v) = spool_ref.stage_id {
        validate_no_control_chars(v, "stage_id")?;
    }
    if let Some(ref v) = spool_ref.agent_execution_id {
        validate_no_control_chars(v, "agent_execution_id")?;
    }
    if let Some(ref v) = spool_ref.agent_id {
        validate_no_control_chars(v, "agent_id")?;
    }
    if let Some(ref v) = spool_ref.content_type {
        validate_no_control_chars(v, "content_type")?;
    }

    // P075-SEC-MED-004: enforce sha256 checksum format (64 lowercase hex chars).
    if spool_ref.checksum_algorithm == "sha256" {
        validate_sha256_checksum_format(&spool_ref.checksum)
            .context("checksum format validation")?;
    }

    // P075-SEC-MED-004: enforce registry-style producer_operation token.
    validate_producer_operation_format(&spool_ref.producer_operation)
        .context("producer_operation format validation")?;

    // P075-SEC-001 / P075-SEC-HIGH-001: validate via canonicalize_summary_json which
    // size-checks, parses, allowlist-validates, and re-serializes. The return value is
    // discarded here (caller must use insert_tx/insert_idempotent which bind the
    // canonical form, not the raw producer string). No extra context layer so that
    // callers see the specific error message ("exceeds maximum length", "disallowed field",
    // etc.) directly without the generic "summary_json validation" wrapper hiding it.
    if let Some(ref summary) = spool_ref.summary_json {
        let _ = canonicalize_summary_json(summary)?;
    }
    Ok(())
}

/// Validate summary_json against the narrow compact-fact allowlist.
///
/// P075-SEC-MED-002: The proposal explicitly forbids raw evidence text in SQLite
/// metadata. Only bounded scalar fields useful for evidence summaries are accepted.
/// Disallowed keys, nested objects/arrays, and oversized string values are all rejected.
///
/// P075-SEC-MED-003: Raw producer-controlled JSON keys are NEVER interpolated into
/// error messages. Errors emit only key length or fixed field-category tokens to
/// prevent raw transcript text, prompt fragments, or newline-injected log forgery from
/// appearing in anyhow errors, logs, or diagnostics.
///
/// Allowed fields:
/// - `line_count`, `chunk_count`, `byte_count`: non-negative integer
/// - `truncated`: boolean
/// - `started_at`, `finished_at`, `first_timestamp`, `last_timestamp`: string ≤ 64 chars
/// - `producer_label`, `producer`: string ≤ 256 chars
pub fn validate_summary_json_content(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    const MAX_TIMESTAMP_LEN: usize = 64;
    const MAX_PRODUCER_LABEL_LEN: usize = 256;

    for (key, value) in obj {
        // P075-SEC-MED-003: reject control characters in keys before any further processing.
        // A key with a newline or NUL could forge log records if echoed in error messages.
        if key.bytes().any(|b| b < 0x20 || b == 0x7f) {
            bail!(
                "summary_json key contains control characters (key_len={})",
                key.len()
            );
        }

        match key.as_str() {
            "line_count" | "chunk_count" | "byte_count" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::Number(n) if n.is_u64() || n.is_i64() => {
                    if let Some(v) = n.as_i64() {
                        if v < 0 {
                            // Field name is a static match arm token — safe to include.
                            bail!("summary_json integer count field must be non-negative");
                        }
                    }
                }
                _ => bail!(
                    "summary_json integer count field has unexpected type {}",
                    json_type_name(value)
                ),
            },
            "truncated" => match value {
                serde_json::Value::Null | serde_json::Value::Bool(_) => {}
                _ => bail!(
                    "summary_json 'truncated' must be a boolean, got {}",
                    json_type_name(value)
                ),
            },
            "started_at" | "finished_at" | "first_timestamp" | "last_timestamp" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::String(s) => {
                    if s.len() > MAX_TIMESTAMP_LEN {
                        bail!(
                            "summary_json timestamp field exceeds {} character limit",
                            MAX_TIMESTAMP_LEN
                        );
                    }
                    // P075-SEC-MED-001: reject control characters in timestamp string values
                    // to prevent log injection when values appear in structured log output.
                    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
                        bail!("summary_json timestamp field contains control characters");
                    }
                    // P075-SEC-MED-001: enforce RFC3339 timestamp format to prevent raw
                    // transcript fragments, prompt text, or arbitrary strings from being
                    // stored as timestamp metadata. Only valid RFC3339 timestamps are accepted.
                    // Empty string is permitted (prefer null for absent timestamps).
                    if !s.is_empty() && DateTime::parse_from_rfc3339(s).is_err() {
                        bail!("summary_json timestamp field must be a valid RFC3339 timestamp");
                    }
                }
                _ => bail!(
                    "summary_json timestamp field must be a string, got {}",
                    json_type_name(value)
                ),
            },
            "producer_label" | "producer" => match value {
                serde_json::Value::Null => {}
                serde_json::Value::String(s) => {
                    if s.len() > MAX_PRODUCER_LABEL_LEN {
                        bail!(
                            "summary_json label field exceeds {} character limit",
                            MAX_PRODUCER_LABEL_LEN
                        );
                    }
                    // P075-SEC-MED-001: enforce registry-style token format for producer
                    // label fields to prevent arbitrary text, transcript fragments, prompt
                    // text, or filesystem paths from being stored as producer metadata.
                    // Allowed: ASCII letters, digits, underscores, dots, hyphens.
                    // Empty string is permitted (field is optional).
                    if !s.is_empty()
                        && !s.bytes().all(|b| {
                            matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-')
                        })
                    {
                        bail!(
                            "summary_json label field must be a registry-style token \
                             (ASCII letters, digits, underscores, dots, or hyphens)"
                        );
                    }
                }
                _ => bail!(
                    "summary_json label field must be a string, got {}",
                    json_type_name(value)
                ),
            },
            // P075-SEC-MED-003: never echo the raw key — emit only the length.
            _ => bail!(
                "summary_json contains disallowed field (key_len={}); \
                 only compact-fact fields are permitted",
                key.len()
            ),
        }
    }
    Ok(())
}

fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Validate a relative path before insertion.
///
/// Rejects backslash separators before segment splitting so that mixed-separator
/// traversal such as `"foo\\..\bar"` cannot bypass the `".."` check. After
/// backslash rejection, normalize_path is a no-op and callers need not normalize
/// before validating.
///
/// P075-LOW-001: NFC normalization (rejecting paths whose NFC form differs from input)
/// is deferred. Wire before Phase 3 producers land using the `unicode-normalization` crate.
pub fn validate_relative_path(path: &str) -> Result<()> {
    if path.is_empty() {
        bail!("relative_path must not be empty");
    }
    // P075-SEC-001: cap length before any further validation to bound allocation.
    if path.len() > MAX_RELATIVE_PATH_LEN {
        bail!(
            "relative_path exceeds maximum length of {} bytes: {}",
            MAX_RELATIVE_PATH_LEN,
            redact_path(path)
        );
    }
    // Reject platform-specific separator ambiguity (P075 relative_path_rules).
    // Backslash rejection also blocks Windows-style absolute paths ("C:\...").
    if path.contains('\\') {
        bail!(
            "relative_path must not contain backslash separators: {}",
            redact_path(path)
        );
    }
    // Reject NUL bytes and ASCII control characters to prevent filesystem API
    // truncation and log injection in Phase 3+ readers (P075-SEC-004).
    if path.bytes().any(|b| b == 0 || b < 0x20) {
        bail!("relative_path must not contain NUL or control characters");
    }
    // Reject absolute paths.
    if std::path::Path::new(path).is_absolute() {
        bail!("relative_path must not be absolute: {}", redact_path(path));
    }
    // Validate each segment after splitting on the only accepted separator.
    for segment in path.split('/') {
        if segment.is_empty() {
            bail!(
                "relative_path must not contain empty segments: {}",
                redact_path(path)
            );
        }
        if segment == ".." {
            bail!(
                "relative_path must not contain '..' traversal segments: {}",
                redact_path(path)
            );
        }
        if segment == "." {
            bail!(
                "relative_path must not contain '.' segments: {}",
                redact_path(path)
            );
        }
    }
    Ok(())
}

/// Normalize a relative path to forward slashes.
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub async fn insert(pool: &PgPool, spool_ref: &EvidenceSpoolRef) -> Result<()> {
    validate_relative_path(&spool_ref.relative_path).context("validate relative_path")?;
    validate_spool_ref_fields(spool_ref).context("validate spool_ref fields")?;
    // Use the DbWriter-owned P061 immediate transaction path instead of BEGIN DEFERRED.
    // to align with the single retry primitive mandated by P075 and avoid contention divergence.
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "p075_evidence_spool_ref_insert",
            crate::write_class::WriteLane::CriticalBarrier,
            "p075_evidence_spool_ref_insert",
        ),
        "p075_evidence_spool_ref_insert",
    )
    .await
    .context("begin insert evidence_spool_ref")?;
    insert_tx(&mut tx, spool_ref).await?;
    tx.commit()
        .await
        .context("commit insert evidence_spool_ref")?;
    Ok(())
}

struct PreparedSpoolRef {
    rel_path: String,
    created_at: String,
    kind: &'static str,
    status: &'static str,
    canonical_summary: Option<String>,
}

fn prepare_spool_ref(
    spool_ref: &EvidenceSpoolRef,
    canonical_context: &'static str,
) -> Result<PreparedSpoolRef> {
    validate_relative_path(&spool_ref.relative_path).context("validate relative_path")?;
    validate_spool_ref_fields(spool_ref).context("validate spool_ref fields")?;
    // P075-SEC-HIGH-001: persist the canonicalized (re-serialized) summary_json, not the
    // raw producer string. canonicalize_summary_json validates and re-serializes the parsed
    // Map, eliminating duplicate-key smuggling (e.g. {"k":1,"k":"<transcript>"}).
    let canonical_summary = spool_ref
        .summary_json
        .as_deref()
        .map(canonicalize_summary_json)
        .transpose()
        .context(canonical_context)?;
    Ok(PreparedSpoolRef {
        rel_path: normalize_path(&spool_ref.relative_path),
        created_at: spool_ref.created_at.to_rfc3339(),
        kind: spool_ref.kind.as_str(),
        status: spool_ref.status.as_str(),
        canonical_summary,
    })
}

fn bind_spool_ref<'q>(
    sql: &'static str,
    spool_ref: &'q EvidenceSpoolRef,
    prepared: &'q PreparedSpoolRef,
) -> sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(sql)
        .bind(&spool_ref.id)
        .bind(spool_ref.metadata_version)
        .bind(&spool_ref.run_id)
        .bind(&spool_ref.stage_execution_id)
        .bind(&spool_ref.stage_id)
        .bind(&spool_ref.agent_execution_id)
        .bind(&spool_ref.agent_id)
        .bind(prepared.kind)
        .bind(&prepared.rel_path)
        .bind(spool_ref.size_bytes)
        .bind(&spool_ref.checksum_algorithm)
        .bind(&spool_ref.checksum)
        .bind(&spool_ref.producer_operation)
        .bind(&spool_ref.content_type)
        .bind(&prepared.canonical_summary)
        .bind(&prepared.created_at)
        .bind(prepared.status)
}

macro_rules! select_spool_ref {
    ($tail:literal) => {
        concat!(
            "SELECT id, metadata_version, run_id, stage_execution_id, stage_id, ",
            "agent_execution_id, agent_id, kind, relative_path, size_bytes, ",
            "checksum_algorithm, checksum, producer_operation, content_type, ",
            "summary_json, created_at, status ",
            "FROM evidence_spool_refs ",
            $tail
        )
    };
}

pub async fn insert_tx(
    tx: &mut Transaction<'_, Postgres>,
    spool_ref: &EvidenceSpoolRef,
) -> Result<()> {
    let prepared = prepare_spool_ref(spool_ref, "canonicalize summary_json for insert_tx")?;
    bind_spool_ref(
        r#"INSERT INTO evidence_spool_refs (
            id, metadata_version, run_id,
            stage_execution_id, stage_id, agent_execution_id, agent_id,
            kind, relative_path, size_bytes,
            checksum_algorithm, checksum, producer_operation,
            content_type, summary_json, created_at, status
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
            $11, $12, $13, $14, $15, $16, $17
        )"#,
        spool_ref,
        &prepared,
    )
    .execute(&mut **tx)
    .await
    .context("insert evidence_spool_ref")?;
    Ok(())
}

/// Atomic idempotent insert — uses ON CONFLICT(run_id, relative_path) DO NOTHING to
/// avoid the SELECT-then-INSERT TOCTOU race (P075-SEC-002, LIFT-REL-06).
///
/// Returns `Ok(true)` if the row was newly inserted, `Ok(false)` if an identical row
/// already existed (same checksum and size_bytes). Returns an error if a conflicting
/// row exists with a different checksum or size, signalling `evidence_metadata_conflict`.
pub async fn insert_idempotent(pool: &PgPool, spool_ref: &EvidenceSpoolRef) -> Result<bool> {
    // Use the DbWriter-owned P061 immediate transaction path instead of BEGIN DEFERRED.
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "p075_evidence_spool_ref_insert_idempotent",
            crate::write_class::WriteLane::CriticalBarrier,
            "p075_evidence_spool_ref_insert_idempotent",
        ),
        "p075_evidence_spool_ref_insert_idempotent",
    )
    .await
    .context("begin insert_idempotent")?;
    let inserted = insert_idempotent_tx(&mut tx, spool_ref).await?;
    tx.commit().await.context("commit insert_idempotent")?;
    Ok(inserted)
}

async fn insert_idempotent_tx(
    tx: &mut Transaction<'_, Postgres>,
    spool_ref: &EvidenceSpoolRef,
) -> Result<bool> {
    let prepared =
        prepare_spool_ref(spool_ref, "canonicalize summary_json for insert_idempotent")?;
    let rel_path = &prepared.rel_path;

    // Single atomic statement: insert and skip silently on (run_id, relative_path) conflict.
    let result = bind_spool_ref(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS id, ($2)::bigint AS metadata_version, ($3)::text AS run_id, ($4)::text AS stage_execution_id, ($5)::text AS stage_id, ($6)::text AS agent_execution_id, ($7)::text AS agent_id, ($8)::text AS kind, ($9)::text AS relative_path, ($10)::bigint AS size_bytes, ($11)::text AS checksum_algorithm, ($12)::text AS checksum, ($13)::text AS producer_operation, ($14)::text AS content_type, ($15)::text AS summary_json, ($16)::text AS created_at, ($17)::text AS status
)
INSERT INTO evidence_spool_refs (id,metadata_version,run_id,stage_execution_id,stage_id,agent_execution_id,agent_id,kind,relative_path,size_bytes,checksum_algorithm,checksum,producer_operation,content_type,summary_json,created_at,status)
    SELECT excluded.id,excluded.metadata_version,excluded.run_id,excluded.stage_execution_id,excluded.stage_id,excluded.agent_execution_id,excluded.agent_id,excluded.kind,excluded.relative_path,excluded.size_bytes,excluded.checksum_algorithm,excluded.checksum,excluded.producer_operation,excluded.content_type,excluded.summary_json,excluded.created_at,excluded.status FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM evidence_spool_refs WHERE (evidence_spool_refs.run_id=excluded.run_id AND evidence_spool_refs.relative_path=excluded.relative_path))"#,
        spool_ref,
        &prepared,
    )
    .execute(&mut **tx)
    .await
    .context("insert_idempotent execute")?;

    if result.rows_affected() == 1 {
        return Ok(true);
    }

    // rows_affected == 0: (run_id, relative_path) conflict — check the existing row.
    let existing = sqlx::query(
        r#"SELECT checksum, size_bytes FROM evidence_spool_refs
           WHERE run_id = $1 AND relative_path = $2"#,
    )
    .bind(&spool_ref.run_id)
    .bind(rel_path)
    .fetch_one(&mut **tx)
    .await
    .context("fetch existing row after idempotent conflict")?;

    let existing_checksum: String = existing.try_get("checksum").context("existing checksum")?;
    let existing_size: i64 = existing
        .try_get("size_bytes")
        .context("existing size_bytes")?;

    if existing_checksum == spool_ref.checksum && existing_size == spool_ref.size_bytes {
        return Ok(false);
    }

    // Mismatch: hard error requiring manual reconcile (LIFT-REL-06, evidence_metadata_conflict_total).
    // P075-SEC-MED-004: run_id is redacted to prevent producer-controlled content from entering
    // error messages. Only the length is emitted for triage. Checksum prefix (12 of 64 hex chars)
    // bounds fingerprinting exposure while retaining enough for incident correlation.
    bail!(
        "evidence_metadata_conflict: run_id_len={} relative_path={} \
         existing checksum_prefix={} new checksum_prefix={}",
        spool_ref.run_id.len(),
        redact_path(rel_path),
        &existing_checksum[..existing_checksum.len().min(12)],
        &spool_ref.checksum[..spool_ref.checksum.len().min(12)]
    );
}

pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<EvidenceSpoolRef>> {
    let row = sqlx::query(
        select_spool_ref!("WHERE id = $1"),
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("find evidence_spool_ref by id")?;

    row.map(parse_row).transpose()
}

/// Find an evidence spool ref by run_id and relative_path.
///
/// P075-SEC-LOW-002: validates the path before normalizing so that an otherwise-invalid
/// backslash-spelled path is rejected rather than silently coerced to a forward-slash
/// equivalent. The evidence path boundary is symmetric across reads and writes.
pub async fn find_by_run_and_path(
    pool: &PgPool,
    run_id: &str,
    relative_path: &str,
) -> Result<Option<EvidenceSpoolRef>> {
    validate_relative_path(relative_path).context("validate relative_path for lookup")?;
    let rel_path = normalize_path(relative_path);
    let row = sqlx::query(
        select_spool_ref!("WHERE run_id = $1 AND relative_path = $2"),
    )
    .bind(run_id)
    .bind(&rel_path)
    .fetch_optional(pool)
    .await
    .context("find evidence_spool_ref by run_id + relative_path")?;

    row.map(parse_row).transpose()
}

pub async fn list_by_run_id(pool: &PgPool, run_id: &str) -> Result<Vec<EvidenceSpoolRef>> {
    let rows = sqlx::query(
        select_spool_ref!("WHERE run_id = $1 ORDER BY created_at ASC"),
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .context("list evidence_spool_refs by run_id")?;

    rows.into_iter().map(parse_row).collect()
}

/// Update status for a spool ref by id.
///
/// Uses the DbWriter-owned P061 immediate transaction path for consistency with insert paths.
/// and to satisfy the single-retry-primitive contract from P075 (bypass-006 retirement).
pub async fn update_status(
    pool: &PgPool,
    id: &str,
    status: EvidenceSpoolRefStatus,
) -> Result<()> {
    let status_str = status.as_str();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "p075_evidence_spool_ref_update_status",
            crate::write_class::WriteLane::CriticalBarrier,
            "p075_evidence_spool_ref_update_status",
        ),
        "p075_evidence_spool_ref_update_status",
    )
    .await
    .context("begin update_status evidence_spool_ref")?;
    sqlx::query("UPDATE evidence_spool_refs SET status = $1 WHERE id = $2")
        .bind(status_str)
        .bind(id)
        .execute(&mut **tx)
        .await
        .context("update evidence_spool_ref status")?;
    tx.commit()
        .await
        .context("commit update_status evidence_spool_ref")?;
    Ok(())
}

// ─── DbWriter routing (Phase 3, retires bypass-006) ─────────────────────────

/// Submit a Class C evidence spool metadata insert through [`DbWriter`].
///
/// File-before-metadata ordering: callers must have completed
/// `write_spool_file()` (fsync + rename) before calling this function.
/// Failure here leaves an orphan-safe fsynced file; the startup sweep recovers it.
///
/// Returns [`WriteResult::Committed`] on success. Validation failures return
/// [`WriteResult::WriteFailed`] without entering the DbWriter queue.
fn build_insert_spool_ref_op(
    spool_ref: &EvidenceSpoolRef,
    operation_name: &'static str,
) -> Option<WriteOperation> {
    validate_relative_path(&spool_ref.relative_path).ok()?;
    validate_spool_ref_fields(spool_ref).ok()?;
    let idempotency_key = format!(
        "{}/{}",
        spool_ref.run_id,
        normalize_path(&spool_ref.relative_path)
    );
    Some(WriteOperation {
        class: WriteClass::C,
        lane: WriteLane::EvidenceMetadata,
        operation_name,
        expected_rows: 1,
        batchable: false,
        barrier: false,
        deadline: WriteClass::C.default_deadline(),
        deadline_reason: None,
        idempotency_key,
        replay_policy: ReplayPolicy::ChecksumIdempotent,
        observed_at: None,
    })
}

async fn finish_dbwriter_tx<T>(
    tx: crate::writer::QueuedTransaction,
    result: Result<T>,
) -> WriteResult {
    match result {
        Ok(_) => match tx.commit().await {
            Ok(()) => WriteResult::Committed,
            Err(_) => WriteResult::WriteFailed,
        },
        Err(_) => {
            let _ = tx.rollback().await;
            WriteResult::WriteFailed
        }
    }
}

pub async fn insert_via_dbwriter(writer: &DbWriter, spool_ref: EvidenceSpoolRef) -> WriteResult {
    let Some(op) = build_insert_spool_ref_op(&spool_ref, "p075_evidence_spool_ref_insert") else {
        return WriteResult::WriteFailed;
    };
    let Ok(mut tx) = writer
        .begin_immediate_transaction(op, "p075_evidence_spool_ref_insert")
        .await
    else {
        return WriteResult::WriteFailed;
    };
    let result = insert_tx(&mut tx, &spool_ref).await;
    finish_dbwriter_tx(tx, result).await
}

/// Submit an idempotent Class C evidence spool metadata insert through [`DbWriter`].
///
/// Uses INSERT OR IGNORE on (run_id, relative_path). Returns
/// [`WriteResult::Committed`] regardless of whether the row was newly inserted
/// or already existed with a matching checksum. Returns [`WriteResult::WriteFailed`]
/// on checksum/size mismatch or validation error.
pub async fn insert_idempotent_via_dbwriter(
    writer: &DbWriter,
    spool_ref: EvidenceSpoolRef,
) -> WriteResult {
    let Some(op) =
        build_insert_spool_ref_op(&spool_ref, "p075_evidence_spool_ref_insert_idempotent")
    else {
        return WriteResult::WriteFailed;
    };
    let Ok(mut tx) = writer
        .begin_immediate_transaction(op, "p075_evidence_spool_ref_insert_idempotent")
        .await
    else {
        return WriteResult::WriteFailed;
    };
    let result = insert_idempotent_tx(&mut tx, &spool_ref).await;
    finish_dbwriter_tx(tx, result).await
}

/// Submit a Class A status update for an evidence spool ref through [`DbWriter`].
///
/// Status transitions (e.g. `available → recovered_orphan`, `available → pending_delete`)
/// are canonical decisions that must be barrier-committed. Uses the spool ref's `id`
/// primary key as the natural idempotency key; applying the same status twice is a no-op.
pub async fn update_status_via_dbwriter(
    writer: &DbWriter,
    id: &str,
    status: EvidenceSpoolRefStatus,
) -> WriteResult {
    let id_owned = id.to_string();
    let status_str = status.as_str();
    let idempotency_key = format!("evsp_status/{}/{}", id, status_str);
    let op = WriteOperation {
        class: WriteClass::A,
        lane: WriteLane::CriticalBarrier,
        operation_name: "p075_evidence_spool_ref_update_status",
        expected_rows: 1,
        batchable: false,
        barrier: true,
        deadline: WriteClass::A.default_deadline(),
        deadline_reason: None,
        idempotency_key,
        replay_policy: ReplayPolicy::NaturalKey,
        observed_at: None,
    };
    let Ok(mut tx) = writer
        .begin_immediate_transaction(op, "p075_evidence_spool_ref_update_status")
        .await
    else {
        return WriteResult::WriteFailed;
    };
    let result = sqlx::query("UPDATE evidence_spool_refs SET status = $1 WHERE id = $2")
        .bind(status.as_str())
        .bind(&id_owned)
        .execute(&mut **tx)
        .await
        .context("update evidence_spool_ref status");
    finish_dbwriter_tx(tx, result).await
}

fn parse_row(row: sqlx::postgres::PgRow) -> Result<EvidenceSpoolRef> {
    let kind_str: String = row.try_get("kind").context("kind")?;
    let kind = EvidenceKind::from_str(&kind_str)
        .ok_or_else(|| anyhow::anyhow!("unknown evidence kind: {kind_str}"))?;

    let status_str: String = row.try_get("status").context("status")?;
    let status = EvidenceSpoolRefStatus::from_str(&status_str)
        .ok_or_else(|| anyhow::anyhow!("unknown evidence status: {status_str}"))?;

    let created_at_str: String = row.try_get("created_at").context("created_at")?;
    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .context("parse created_at")?
        .with_timezone(&Utc);

    Ok(EvidenceSpoolRef {
        id: row.try_get("id").context("id")?,
        metadata_version: row
            .try_get("metadata_version")
            .context("metadata_version")?,
        run_id: row.try_get("run_id").context("run_id")?,
        stage_execution_id: row
            .try_get("stage_execution_id")
            .context("stage_execution_id")?,
        stage_id: row.try_get("stage_id").context("stage_id")?,
        agent_execution_id: row
            .try_get("agent_execution_id")
            .context("agent_execution_id")?,
        agent_id: row.try_get("agent_id").context("agent_id")?,
        kind,
        relative_path: row.try_get("relative_path").context("relative_path")?,
        size_bytes: row.try_get("size_bytes").context("size_bytes")?,
        checksum_algorithm: row
            .try_get("checksum_algorithm")
            .context("checksum_algorithm")?,
        checksum: row.try_get("checksum").context("checksum")?,
        producer_operation: row
            .try_get("producer_operation")
            .context("producer_operation")?,
        content_type: row.try_get("content_type").context("content_type")?,
        summary_json: row.try_get("summary_json").context("summary_json")?,
        created_at,
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    async fn test_pool() -> PgPool {
        let pool = crate::pg_fixture::open("").await.unwrap();
        let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer).await.unwrap();
        pool
    }

    const VALID_CHECKSUM: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    const MISMATCH_CHECKSUM: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    async fn insert_raw_spool_ref(
        pool: &PgPool,
        id: &str,
        run_id: &str,
        kind: &str,
        relative_path: &str,
        size_bytes: i64,
        status: &str,
    ) -> std::result::Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
        sqlx::query(
            r#"INSERT INTO evidence_spool_refs
               (id, metadata_version, run_id, kind, relative_path, size_bytes,
                checksum_algorithm, checksum, producer_operation, created_at, status)
               VALUES ($1, 1, $2, $3, $4, $5, 'sha256', 'abc', 'op', '2025-01-01T00:00:00Z', $6)"#,
        )
        .bind(id)
        .bind(run_id)
        .bind(kind)
        .bind(relative_path)
        .bind(size_bytes)
        .bind(status)
        .execute(pool)
        .await
    }

    fn summary_map_with(key: &str, value: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut map = serde_json::Map::new();
        map.insert(key.to_string(), serde_json::Value::String(value.to_string()));
        map
    }

    fn make_ref(id: &str, run_id: &str, relative_path: &str) -> EvidenceSpoolRef {
        EvidenceSpoolRef {
            id: id.to_string(),
            metadata_version: 1,
            run_id: run_id.to_string(),
            stage_execution_id: Some("stage-exec-1".to_string()),
            stage_id: Some("stage-1".to_string()),
            agent_execution_id: Some("agent-exec-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            kind: EvidenceKind::Transcript,
            relative_path: relative_path.to_string(),
            size_bytes: 4096,
            checksum_algorithm: "sha256".to_string(),
            checksum: VALID_CHECKSUM.to_string(),
            producer_operation: "p075_evidence_spool_ref_insert".to_string(),
            content_type: Some("text/plain".to_string()),
            summary_json: Some(r#"{"line_count":100}"#.to_string()),
            created_at: Utc::now(),
            status: EvidenceSpoolRefStatus::Available,
        }
    }

    fn make_ref_with_summary(summary: Option<&str>) -> EvidenceSpoolRef {
        let mut r = make_ref("evsp_sj_test", "run-sj", "evidence/runs/run-sj/f.jsonl");
        r.summary_json = summary.map(str::to_string);
        r
    }

    #[tokio::test]
    async fn crud_idempotency_unique_and_status_lifecycle() {
        let pool = test_pool().await;
        let r1 = make_ref("evsp_001", "run-1", "evidence/runs/run-1/transcript.jsonl");
        insert(&pool, &r1).await.unwrap();
        let found = find_by_id(&pool, "evsp_001").await.unwrap().unwrap();
        assert_eq!((found.id.as_str(), found.run_id.as_str(), found.kind, found.status), ("evsp_001", "run-1", EvidenceKind::Transcript, EvidenceSpoolRefStatus::Available));
        assert_eq!(find_by_run_and_path(&pool, "run-1", "evidence/runs/run-1/transcript.jsonl").await.unwrap().unwrap().id, "evsp_001");

        // Idempotent same checksum vs mismatch conflict (no raw run_id leak).
        let r3 = make_ref("evsp_003", "run-3", "evidence/runs/run-3/ts.jsonl");
        assert!(insert_idempotent(&pool, &r3).await.unwrap());
        assert!(!insert_idempotent(&pool, &r3).await.unwrap());
        let mut mismatch = r3.clone();
        mismatch.id = "evsp_005".to_string();
        mismatch.checksum = MISMATCH_CHECKSUM.to_string();
        let err = insert_idempotent(&pool, &mismatch).await.unwrap_err().to_string();
        assert!(err.contains("evidence_metadata_conflict") && !err.contains("run-3"), "err={err}");

        // UNIQUE (run_id, relative_path)
        let mut dup_path = r1.clone();
        dup_path.id = "evsp_011".to_string();
        assert!(insert(&pool, &dup_path).await.is_err());

        // Oversized field rejected before DB hit.
        let mut oversized = make_ref("evsp_db_id", "run-test", "evidence/runs/run-test/g.jsonl");
        oversized.id = "x".repeat(MAX_ID_LEN + 1);
        assert!(insert(&pool, &oversized).await.is_err());

        // Status update and list_by_run_id ordering/filtering.
        update_status(&pool, "evsp_001", EvidenceSpoolRefStatus::PendingDelete).await.unwrap();
        assert_eq!(find_by_id(&pool, "evsp_001").await.unwrap().unwrap().status, EvidenceSpoolRefStatus::PendingDelete);
        for (id, run, path) in [
            ("evsp_030", "run-30", "evidence/runs/run-30/a.jsonl"),
            ("evsp_031", "run-30", "evidence/runs/run-30/b.jsonl"),
            ("evsp_032", "run-99", "evidence/runs/run-99/c.jsonl"),
        ] {
            insert(&pool, &make_ref(id, run, path)).await.unwrap();
        }
        let listed = list_by_run_id(&pool, "run-30").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|r| r.run_id == "run-30"));
    }

    #[tokio::test]
    async fn insert_idempotent_concurrent_same_checksum_is_safe() {
        let pool = test_pool().await;
        let r1 = make_ref("evsp_conc_001", "run-conc", "evidence/runs/run-conc/ts.jsonl");
        let r2 = r1.clone();
        let (p1, p2) = (pool.clone(), pool.clone());
        let (res1, res2) = tokio::join!(
            tokio::spawn(async move { insert_idempotent(&p1, &r1).await }),
            tokio::spawn(async move { insert_idempotent(&p2, &r2).await }),
        );
        assert!(res1.unwrap().unwrap() ^ res2.unwrap().unwrap());
    }

    #[tokio::test]
    async fn check_constraints_matrix_at_db_level() {
        let pool = test_pool().await;
        let oversized_run = "r".repeat(513);
        for (id, run, kind, path, size, status, ok) in [
            ("x1", "r", "BAD_KIND", "path/f", 0, "available", false),
            ("x2", "r", "transcript", "path/g", 0, "BAD_STATUS", false),
            ("x3", "r", "transcript", "path/h", -1, "available", false),
            ("x4", "r", "transcript", "", 0, "available", false),
            ("sec002_abs", "r", "transcript", "/absolute/path", 0, "available", false),
            ("sec002_trav", "r", "transcript", "foo/../bar", 0, "available", false),
            ("sec002_dd", "r", "transcript", "..", 0, "available", false),
            ("sec002_dot", "r", "transcript", "foo/./bar", 0, "available", false),
            ("sec002_ds", "r", "transcript", "foo//bar", 0, "available", false),
            ("sec002_rid", oversized_run.as_str(), "transcript", "evidence/runs/sec002/f.jsonl", 0, "available", false),
            ("sec002_ok", "r", "transcript", "evidence/runs/run-1/ts.jsonl", 0, "available", true),
        ] {
            let res = insert_raw_spool_ref(&pool, id, run, kind, path, size, status).await;
            assert_eq!(res.is_ok(), ok, "case id={id} path={path:?}");
        }
        let large_json = format!(r#"{{"data":"{}"}}"#, "x".repeat(8200));
        let res = sqlx::query(
            r#"INSERT INTO evidence_spool_refs
               (id, metadata_version, run_id, kind, relative_path, size_bytes,
                checksum_algorithm, checksum, producer_operation,
                content_type, summary_json, created_at, status)
               VALUES ('x5','1','r','transcript','path/j',0,'sha256','abc','op',
                       NULL, $1, '2025-01-01T00:00:00Z','available')"#,
        )
        .bind(&large_json)
        .execute(&pool)
        .await;
        assert!(res.is_err(), "summary_json > 8192 bytes must fail CHECK");
    }

    #[tokio::test]
    async fn find_by_run_and_path_validates_before_normalizing() {
        let pool = test_pool().await;
        assert!(find_by_run_and_path(&pool, "run-1", "foo\\bar\\baz.jsonl").await.is_err());
        assert!(find_by_run_and_path(&pool, "run-1", "foo/../bar.jsonl").await.is_err());
        assert!(find_by_run_and_path(&pool, "run-1", "evidence/runs/run-1/ts.jsonl").await.unwrap().is_none());
    }

    #[test]
    fn validate_relative_path_and_enums_matrix() {
        for bad in [
            "/absolute/path",
            "foo/../bar",
            "",
            "foo//bar",
            "foo\\..\\bar",
            "foo\\bar",
            "foo/./bar",
            "foo\0bar",
            "foo\nbar",
        ] {
            assert!(validate_relative_path(bad).is_err(), "must reject {bad:?}");
        }
        assert!(validate_relative_path("evidence/runs/run-1/ts.jsonl").is_ok());
        let oversized = "a".repeat(MAX_RELATIVE_PATH_LEN + 1);
        assert!(validate_relative_path(&oversized).unwrap_err().to_string().contains("exceeds maximum length"));
        assert_eq!(normalize_path("foo\\bar\\baz"), "foo/bar/baz");

        for kind in [
            EvidenceKind::Transcript,
            EvidenceKind::ToolTrace,
            EvidenceKind::Stdout,
            EvidenceKind::Stderr,
            EvidenceKind::Receipt,
            EvidenceKind::RuntimeEvent,
            EvidenceKind::ModelDelta,
            EvidenceKind::DeliveryReadback,
        ] {
            assert_eq!(EvidenceKind::from_str(kind.as_str()).unwrap(), kind);
        }
        for status in [
            EvidenceSpoolRefStatus::Available,
            EvidenceSpoolRefStatus::LegacyAbsent,
            EvidenceSpoolRefStatus::MissingFile,
            EvidenceSpoolRefStatus::ChecksumMismatch,
            EvidenceSpoolRefStatus::RecoveredOrphan,
            EvidenceSpoolRefStatus::PendingDelete,
        ] {
            assert_eq!(EvidenceSpoolRefStatus::from_str(status.as_str()).unwrap(), status);
        }
    }

    #[test]
    fn validate_spool_ref_fields_matrix() {
        assert!(validate_spool_ref_fields(&make_ref("ok", "run-test", "evidence/runs/run-test/f.jsonl")).is_ok());
        let cases: Vec<(&str, Box<dyn Fn(&mut EvidenceSpoolRef)>)> = vec![
            ("oversized_id", Box::new(|r| r.id = "x".repeat(MAX_ID_LEN + 1))),
            ("oversized_checksum", Box::new(|r| r.checksum = "a".repeat(MAX_CHECKSUM_LEN + 1))),
            ("oversized_content_type", Box::new(|r| r.content_type = Some("t".repeat(MAX_CONTENT_TYPE_LEN + 1)))),
            ("oversized_producer_op", Box::new(|r| r.producer_operation = "p".repeat(MAX_PRODUCER_OPERATION_LEN + 1))),
            ("oversized_run_id", Box::new(|r| r.run_id = "r".repeat(MAX_IDENTITY_FIELD_LEN + 1))),
            ("oversized_stage_exec_id", Box::new(|r| r.stage_execution_id = Some("s".repeat(MAX_IDENTITY_FIELD_LEN + 1)))),
            ("oversized_agent_id", Box::new(|r| r.agent_id = Some("a".repeat(MAX_IDENTITY_FIELD_LEN + 1)))),
            ("nul_run_id", Box::new(|r| r.run_id = "run\x00injected".into())),
            ("nl_id", Box::new(|r| r.id = "evsp\ninjected".into())),
            ("ctrl_stage_id", Box::new(|r| r.stage_id = Some("stage\x01bad".into()))),
            ("crlf_content_type", Box::new(|r| r.content_type = Some("text/plain\r\nX-Injected: header".into()))),
            ("uppercase_checksum", Box::new(|r| r.checksum = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789".into())),
            ("short_checksum", Box::new(|r| r.checksum = "abcdef012345".into())),
            ("space_producer_op", Box::new(|r| r.producer_operation = "p075 evidence spool".into())),
            ("empty_producer_op", Box::new(|r| r.producer_operation.clear())),
        ];
        for (label, mutate) in cases {
            let mut r = make_ref("evsp_case", "run-test", "evidence/runs/run-test/f.jsonl");
            mutate(&mut r);
            assert!(validate_spool_ref_fields(&r).is_err(), "expected err for {label}");
        }
    }

    #[test]
    fn summary_json_shape_allowlist_and_size_matrix() {
        for valid in [
            None,
            Some(r#"{"line_count":100,"chunk_count":5,"truncated":false}"#),
            Some(r#"{"line_count":1000,"chunk_count":10,"byte_count":51200,"truncated":false,"started_at":"2025-01-01T00:00:00Z","finished_at":"2025-01-01T00:01:00Z","producer_label":"acp_transcript_v1"}"#),
            Some(r#"{"line_count":42,"truncated":true}"#),
            Some(r#"{"line_count":null,"truncated":null,"started_at":null}"#),
        ] {
            assert!(validate_spool_ref_fields(&make_ref_with_summary(valid)).is_ok(), "summary={valid:?}");
        }
        let oversized_label = format!(r#"{{"producer_label":"{}"}}"#, "p".repeat(257));
        let oversized_ts = format!(r#"{{"started_at":"{}"}}"#, "2025-01-01T00:00:00Z".repeat(4));
        for (payload, expected_substr) in [
            (r#"["not","an","object"]"#, None),
            (r#""plain string""#, None),
            ("not valid json", None),
            (r#""token=super_secret_summary_json_value""#, Some("summary_json must be a valid JSON object")),
            (r#"{"content":"raw transcript text"}"#, Some("disallowed field")),
            (r#"{"stdout":"ls -la output","stderr":""}"#, None),
            (r#"{"prompt":"system instructions","text":"model response"}"#, None),
            (r#"{"nested":{"key":"value"}}"#, Some("disallowed field")),
            (r#"{"line_count":[1,2,3]}"#, None),
            (r#"{"line_count":"100"}"#, None),
            (r#"{"truncated":1}"#, None),
            (oversized_label.as_str(), Some("character limit")),
            (oversized_ts.as_str(), None),
            (r#"{"unknown_field":"value"}"#, Some("disallowed field")),
            (r#"{"line_count":-1}"#, None),
        ] {
            let err = format!("{:#}", validate_spool_ref_fields(&make_ref_with_summary(Some(payload))).unwrap_err());
            assert!(!err.contains("super_secret_summary_json_value"), "leaked raw payload: {err}");
            if let Some(substr) = expected_substr {
                assert!(err.contains(substr) || err.contains("exceeds"), "expected {substr:?} in {err:?}");
            }
        }
        let oversized_non_json = "x".repeat(MAX_SUMMARY_JSON_LEN + 1);
        let oversized_json = format!(r#"{{"key":"{}"}}"#, "v".repeat(MAX_SUMMARY_JSON_LEN));
        for raw in [oversized_non_json.as_str(), oversized_json.as_str()] {
            let err = validate_spool_ref_fields(&make_ref_with_summary(Some(raw))).unwrap_err().to_string();
            assert!(err.contains("exceeds maximum length"), "expected pre-parse size error: {err}");
        }
    }

    #[test]
    fn summary_json_timestamps_labels_and_error_redaction_matrix() {
        for (k, v, forbidden) in [
            ("started_at", "User: Hello what is the answer?", None),
            ("first_timestamp", "2025-01-01\nX-Injected: forged", Some("forged")),
            ("last_timestamp", "2025-01-01\x00poisoned", None),
            ("producer_label", "acp transcript v1", None),
            ("producer", "acp\ninjection", None),
            ("producer_label", "../secret/path", None),
            ("super_secret_api_key", "my-private-token-12345", Some("super_secret_api_key")),
            ("field\nX-Injected: forged-log-line", "value", Some("forged-log-line")),
            ("key\x00secret", "val", Some("secret")),
        ] {
            let err = format!("{:#}", validate_summary_json_content(&summary_map_with(k, v)).unwrap_err());
            if let Some(bad) = forbidden {
                assert!(!err.contains(bad), "leaked {bad:?} in {err:?}");
            }
        }
        let mut ts_map = serde_json::Map::new();
        ts_map.insert("started_at".into(), serde_json::Value::String("2025-01-01T00:00:00Z".into()));
        ts_map.insert("finished_at".into(), serde_json::Value::String("2025-01-01T00:01:30.123+00:00".into()));
        assert!(validate_summary_json_content(&ts_map).is_ok());
        assert!(validate_summary_json_content(&summary_map_with("started_at", "")).is_ok());
        assert!(validate_summary_json_content(&summary_map_with("producer_label", "")).is_ok());
        for label in ["acp_transcript_v1", "codex.tool-trace", "gemini-stream-v2", "P075.evidence.writer"] {
            assert!(validate_summary_json_content(&summary_map_with("producer_label", label)).is_ok(), "{label}");
        }
    }

    #[test]
    fn canonicalize_summary_json_eliminates_duplicate_keys() {
        assert!(canonicalize_summary_json(r#"{"line_count":1,"line_count":"raw evidence text"}"#).is_err());
        let canonical = canonicalize_summary_json(r#"{"line_count":1,"line_count":2}"#).unwrap();
        let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&canonical).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map["line_count"].as_i64(), Some(2));
        assert!(!canonical.contains(','));
    }

    #[tokio::test]
    async fn insert_and_idempotent_persist_canonical_summary_json() {
        let pool = test_pool().await;
        let mut r1 = make_ref("evsp_dup_001", "run-dup", "evidence/runs/run-dup/ts.jsonl");
        r1.summary_json = Some(r#"{"line_count":42,"truncated":false}"#.to_string());
        insert(&pool, &r1).await.unwrap();
        let m1: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&find_by_id(&pool, "evsp_dup_001").await.unwrap().unwrap().summary_json.unwrap()).unwrap();
        assert_eq!((m1["line_count"].as_i64(), m1["truncated"].as_bool()), (Some(42), Some(false)));

        let mut r2 = make_ref("evsp_dup_002", "run-dup2", "evidence/runs/run-dup2/ts.jsonl");
        r2.summary_json = Some(r#"{"chunk_count":10,"producer_label":"test_v1"}"#.to_string());
        assert!(insert_idempotent(&pool, &r2).await.unwrap());
        let m2: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&find_by_id(&pool, "evsp_dup_002").await.unwrap().unwrap().summary_json.unwrap()).unwrap();
        assert_eq!((m2["chunk_count"].as_i64(), m2["producer_label"].as_str()), (Some(10), Some("test_v1")));
    }
}
