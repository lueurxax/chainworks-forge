//! The queue transaction owns its terminal receipt.

use super::get;
use crate::{evidence_spool::sha256_hex, review_storage::REMOTE_DEADLINE};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sqlx::PgPool;
#[derive(sqlx::FromRow, Serialize, serde::Deserialize, Debug, PartialEq)]
pub(super) struct Receipt {
    pub(super) work_item_id: String,
    pub(super) attempt_count: i64,
    pub(super) kind: String,
    pub(super) run_id: Option<String>,
    pub(super) stage_id: Option<String>,
    pub(super) agent_execution_id: Option<String>,
    pub(super) completed_at: Option<String>,
    pub(super) receipt_id: String,
}

impl Receipt {
    // Match the compact array produced by the PostgreSQL command trigger.
    // Native advance and invoke have separate receipt validators.
    pub(super) fn validate_command(&self) -> Result<()> {
        if matches!(self.kind.as_str(), "invoke_agent" | "advance_run") {
            return Ok(());
        }
        let at = self
            .completed_at
            .as_deref()
            .context("missing_completion_timestamp")?;
        chrono::DateTime::parse_from_rfc3339(at).context("invalid_completion_timestamp")?;
        let encoded = serde_json::to_vec(&(
            &self.kind,
            &self.work_item_id,
            self.attempt_count,
            &self.run_id,
            &self.stage_id,
            &self.agent_execution_id,
            at,
        ))?;
        ensure!(
            self.agent_execution_id.is_none() && self.receipt_id == sha256_hex(&encoded)[..32],
            "completion_receipt_mismatch"
        );
        Ok(())
    }

    pub(super) fn hash(&self) -> Result<String> {
        Ok(sha256_hex(&serde_json::to_vec(self)?))
    }
}

/// A lost PostgreSQL response is safe to retry. The identity alone cannot
/// acknowledge a different execution, timestamp, or restored namespace.
pub(crate) async fn unsettled_times(
    pool: &PgPool,
) -> Result<Option<std::collections::HashMap<String, Option<String>>>> {
    let Some(store) = get(pool) else {
        return Ok(None);
    };
    // A concurrent control writer sets the unknown-outcome fence before
    // sending COMMIT. Join its barrier before checking the reply or taking a
    // connection. Keep the same deadline and guard through the receipt read.
    let deadline = tokio::time::Instant::now() + REMOTE_DEADLINE;
    let _admission = tokio::time::timeout_at(deadline, store.publication_read())
        .await
        .context("startup_receipt_admission_timeout")?;
    super::authority::native::require_confirmed(&store)?;
    let rows: Vec<(String, Option<String>, bool)> = tokio::time::timeout_at(
        deadline,
        sqlx::query_as(
            "SELECT w.id,r.completed_at,r.receipt_id IS NOT NULL
             FROM public.work_items w
             LEFT JOIN public.work_item_completions r ON r.store_id=w.store_id AND r.work_item_id=w.id
                AND r.run_id=w.run_id AND r.attempt_count=w.attempt_count AND r.kind=w.kind
             JOIN public.publication_guards a ON a.store_id=w.store_id
                AND a.relation='control_agent_executions' AND a.identity=w.payload_json::jsonb->'p058_claimed'->>'agent_execution_id'
             WHERE w.store_id=$1 AND w.status='completed' AND w.kind='invoke_agent'
                AND a.facts->>'lifecycle_status'='running'
                AND (r.agent_execution_id IS NULL OR r.agent_execution_id=a.identity)"
        ).bind(&store.id).fetch_all(&store.pg),
    ).await??;
    super::authority::native::require_confirmed(&store)?;
    ensure!(rows.iter().all(|r| r.2), "completion_time_unavailable");
    Ok(Some(rows.into_iter().map(|(id, at, _)| (id, at)).collect()))
}
