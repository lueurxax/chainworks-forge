//! Reads historical P081 approval results during the command handler's replay preflight.
//! P083 records new approval settlements in the command idempotency ledger.

use anyhow::{Context, Result};
use sqlx::Row;

#[derive(Debug, Clone)]
pub struct ApprovalMutationIdempotencyRecord {
    pub idempotency_key: String,
    pub approval_id: String,
    pub action: String,
    pub caller_fingerprint: String,
    pub request_id: Option<String>,
    /// SEC-P081-M002: sha256 of canonical request fields (approval_id, action,
    /// caller_class, principal_id). Stored alongside the key so same-key/different-
    /// canonical-request can be detected as IDEMPOTENCY_CONFLICT without side effects.
    pub request_hash: Option<String>,
    pub command_journal_id: String,
    pub result_hash: Option<String>,
    pub committed_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Look up an existing idempotency record by key inside a caller-owned transaction.
/// SEC-P081-MED-001: Must run inside the same BEGIN IMMEDIATE settlement transaction
/// as the terminal-state check so concurrent retries cannot race past the record.
pub async fn find_by_key_tx<'c>(
    tx: &mut sqlx::Transaction<'c, sqlx::Sqlite>,
    idempotency_key: &str,
) -> Result<Option<ApprovalMutationIdempotencyRecord>> {
    let row = sqlx::query(
        r#"SELECT idempotency_key, approval_id, action, caller_fingerprint,
                  request_id, request_hash, command_journal_id, result_hash,
                  committed_at_ms, expires_at_ms
           FROM approval_mutation_idempotency
           WHERE idempotency_key = ?1"#,
    )
    .bind(idempotency_key)
    .fetch_optional(&mut **tx)
    .await
    .context("approval_mutation_idempotency: find_by_key_tx")?;

    Ok(row.map(|r| ApprovalMutationIdempotencyRecord {
        idempotency_key: r.get("idempotency_key"),
        approval_id: r.get("approval_id"),
        action: r.get("action"),
        caller_fingerprint: r.get("caller_fingerprint"),
        request_id: r.get("request_id"),
        request_hash: r.get("request_hash"),
        command_journal_id: r.get("command_journal_id"),
        result_hash: r.get("result_hash"),
        committed_at_ms: r.get("committed_at_ms"),
        expires_at_ms: r.get("expires_at_ms"),
    }))
}
