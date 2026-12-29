use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Row, Postgres, PgPool, Transaction};

use domain::side_effect::{
    SideEffect, SideEffectAttempt, SideEffectAttemptId, SideEffectId, SideEffectSettlementId,
    SideEffectStatus, NATIVE_RELEASE_KEY_PREFIX,
};

// ── Parse helpers ─────────────────────────────────────────────────────────────

macro_rules! side_effect_columns {
    () => {
        "id, run_id, stage_execution_id, agent_execution_id,
                 effect_kind, target_key,
                 idempotency_key, idempotency_key_version,
                 request_fingerprint, request_fingerprint_version,
                 status, owner_instance_id,
                 lease_acquired_at, lease_renewed_at, lease_expires_at,
                 deadline_at, external_write_started_at, external_write_attempted,
                 attempt_budget_remaining, expected_evidence_json,
                 observed_evidence_summary_json, evidence_root,
                 last_error_kind, last_error, settlement_txn_id,
                 created_at, updated_at"
    };
}

macro_rules! unresolved_statuses {
    () => {
        "('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable')"
    };
}

/// A versioned release effect that no live owner holds and that was never
/// dispatched. The dispatch marker commits before any operation starts, so a
/// zero proves that nothing was sent. Binds the current time as $1.
macro_rules! abandoned_before_dispatch {
    () => {
        "(idempotency_key LIKE 'forge-release-v1:%'
           AND external_write_attempted = 0
           AND external_write_started_at IS NULL
           AND COALESCE(lease_expires_at, deadline_at)::timestamptz < $1::text::timestamptz
           AND NOT EXISTS (
             SELECT 1 FROM side_effect_settlements s WHERE s.side_effect_id = side_effects.id
           ))"
    };
}

macro_rules! select_side_effects {
    ($($clause:tt)+) => {
        concat!(
            "SELECT ",
            side_effect_columns!(),
            " FROM side_effects ",
            $($clause)+
        )
    };
}

fn fmt_dt_opt(t: Option<DateTime<Utc>>) -> Option<String> {
    t.map(|v| v.to_rfc3339())
}

fn parse_dt(s: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(s)
        .with_context(|| format!("parse datetime: {s}"))?
        .with_timezone(&Utc))
}

fn parse_dt_opt(s: Option<String>) -> Result<Option<DateTime<Utc>>> {
    s.map(|v| parse_dt(&v)).transpose()
}

use crate::session_store::reader::{Reader, diagnostics::Record};

fn parse_side_effect(row: sqlx::postgres::PgRow) -> Result<SideEffect> {
    decode_effect(Record::Local(&row))
}

fn decode_effect(row: Record<'_>) -> Result<SideEffect> {
    use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
    use std::str::FromStr;

    let effect_kind: String = row.field("effect_kind")?;
    let status: String = row.field("status")?;
    let run_id: String = row.field("run_id")?;
    let stage_execution_id: String = row.field("stage_execution_id")?;
    let agent_execution_id: Option<String> = row.field("agent_execution_id")?;
    let external_write_attempted: i64 = row.field("external_write_attempted")?;

    Ok(SideEffect {
        id: SideEffectId::from_str(&row.field::<String>("id")?),
        run_id: RunId::from_str(&run_id).with_context(|| format!("parse run_id: {run_id}"))?,
        stage_execution_id: StageExecutionId::from_str(&stage_execution_id)
            .with_context(|| format!("parse stage_execution_id: {stage_execution_id}"))?,
        agent_execution_id: agent_execution_id
            .as_deref()
            .map(AgentExecutionId::from_str)
            .transpose()
            .with_context(|| "parse agent_execution_id")?,
        effect_kind: effect_kind.parse().map_err(|e: String| anyhow!("{}", e))?,
        target_key: row.field("target_key")?,
        idempotency_key: row.field("idempotency_key")?,
        idempotency_key_version: row.field("idempotency_key_version")?,
        request_fingerprint: row.field("request_fingerprint")?,
        request_fingerprint_version: row.field("request_fingerprint_version")?,
        status: status.parse().map_err(|e: String| anyhow!("{}", e))?,
        owner_instance_id: row.field("owner_instance_id")?,
        lease_acquired_at: parse_dt_opt(row.field("lease_acquired_at")?)?,
        lease_renewed_at: parse_dt_opt(row.field("lease_renewed_at")?)?,
        lease_expires_at: parse_dt_opt(row.field("lease_expires_at")?)?,
        deadline_at: parse_dt_opt(row.field("deadline_at")?)?,
        external_write_started_at: parse_dt_opt(row.field("external_write_started_at")?)?,
        external_write_attempted: external_write_attempted != 0,
        attempt_budget_remaining: row.field("attempt_budget_remaining")?,
        expected_evidence_json: row.field("expected_evidence_json")?,
        observed_evidence_summary_json: row.field("observed_evidence_summary_json")?,
        evidence_root: row.field("evidence_root")?,
        last_error_kind: row.field("last_error_kind")?,
        last_error: row.field("last_error")?,
        settlement_txn_id: row.field("settlement_txn_id")?,
        created_at: parse_dt(&row.field::<String>("created_at")?)?,
        updated_at: parse_dt(&row.field::<String>("updated_at")?)?,
    })
}

// ── Insert ────────────────────────────────────────────────────────────────────

pub async fn insert(pool: &PgPool, effect: &SideEffect) -> Result<()> {
    let mut command_tx=crate::writer::begin_repository_transaction(pool,"side_effects.insert").await?;
    sqlx::query(concat!(
        "INSERT INTO side_effects (",
        side_effect_columns!(),
        ") VALUES (
               $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
               $11, $12, $13, $14, $15, $16, $17, $18, $19, $20,
               $21, $22, $23, $24, $25, $26, $27
           )"
    ))
    .bind(effect.id.as_ref())
    .bind(effect.run_id.to_string())
    .bind(effect.stage_execution_id.to_string())
    .bind(effect.agent_execution_id.as_ref().map(|a| a.to_string()))
    .bind(effect.effect_kind.to_string())
    .bind(&effect.target_key)
    .bind(&effect.idempotency_key)
    .bind(effect.idempotency_key_version)
    .bind(&effect.request_fingerprint)
    .bind(effect.request_fingerprint_version)
    .bind(effect.status.to_string())
    .bind(&effect.owner_instance_id)
    .bind(fmt_dt_opt(effect.lease_acquired_at))
    .bind(fmt_dt_opt(effect.lease_renewed_at))
    .bind(fmt_dt_opt(effect.lease_expires_at))
    .bind(fmt_dt_opt(effect.deadline_at))
    .bind(fmt_dt_opt(effect.external_write_started_at))
    .bind(i64::from(effect.external_write_attempted))
    .bind(effect.attempt_budget_remaining)
    .bind(&effect.expected_evidence_json)
    .bind(&effect.observed_evidence_summary_json)
    .bind(&effect.evidence_root)
    .bind(&effect.last_error_kind)
    .bind(&effect.last_error)
    .bind(&effect.settlement_txn_id)
    .bind(effect.created_at.to_rfc3339())
    .bind(effect.updated_at.to_rfc3339())
    .execute(&mut **command_tx)
    .await
    .context("insert side_effect")?;
    command_tx.commit().await?;
    Ok(())
}

// ── Find ──────────────────────────────────────────────────────────────────────

pub async fn find_by_id(pool: &PgPool, id: &SideEffectId) -> Result<Option<SideEffect>> {
    find_by_id_conn(&mut *pool.acquire().await?, id).await
}

pub async fn find_by_id_conn(
    conn: &mut sqlx::PgConnection,
    id: &SideEffectId,
) -> Result<Option<SideEffect>> {
    let row = sqlx::query(select_side_effects!("WHERE id = $1"))
        .bind(id.as_ref())
        .fetch_optional(conn)
        .await
        .context("find side_effect by id")?;

    row.map(parse_side_effect).transpose()
}

pub async fn find_by_idempotency_key(pool: &PgPool, key: &str) -> Result<Option<SideEffect>> {
    let row = sqlx::query(select_side_effects!("WHERE idempotency_key = $1"))
        .bind(key)
        .fetch_optional(pool)
        .await
        .context("find side_effect by idempotency_key")?;

    row.map(parse_side_effect).transpose()
}

// ── List unresolved ───────────────────────────────────────────────────────────

pub async fn list_unresolved_for_run(pool: &PgPool, run_id: &str) -> Result<Vec<SideEffect>> {
    if let Some(reader) = Reader::operator(pool).await? {
        return reader
            .unresolved(run_id)
            .await?
            .iter()
            .map(|facts| decode_effect(Record::Facts(facts)))
            .collect();
    }
    query_unresolved_for_run(pool, run_id, "list unresolved side_effects for run").await
}

pub async fn list_unresolved_for_stage(
    pool: &PgPool,
    stage_execution_id: &str,
) -> Result<Vec<SideEffect>> {
    query_unresolved_for_stage(pool, stage_execution_id).await
}

/// Transaction-scoped variant of `list_unresolved_for_run`. Callers that already
/// hold an open `BEGIN IMMEDIATE` transaction on a single-connection pool (e.g.
/// command handlers, in-memory test pools) must use this to avoid deadlocking.
pub async fn list_unresolved_for_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
) -> Result<Vec<SideEffect>> {
    query_unresolved_for_run(
        &mut **tx,
        run_id,
        "list unresolved side_effects for run (tx)",
    )
    .await
}

async fn query_unresolved_for_run<'e>(
    reader: impl sqlx::Executor<'e, Database = Postgres>,
    run_id: &str,
    context: &'static str,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(concat!(
        "WHERE run_id = $1 AND status IN ",
        unresolved_statuses!(),
        " ORDER BY created_at ASC"
    )))
    .bind(run_id)
    .fetch_all(reader)
    .await
    .context(context)?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// Transaction-scoped variant of `list_unresolved_for_stage`. Callers that already
/// hold an open `BEGIN IMMEDIATE` transaction on a single-connection pool must use
/// this to avoid deadlocking against themselves on pool acquire.
pub async fn list_unresolved_for_stage_tx(
    tx: &mut Transaction<'_, Postgres>,
    stage_execution_id: &str,
) -> Result<Vec<SideEffect>> {
    query_unresolved_for_stage(&mut **tx, stage_execution_id).await
}

async fn query_unresolved_for_stage<'e>(
    reader: impl sqlx::Executor<'e, Database = Postgres>,
    stage_execution_id: &str,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(concat!(
        "WHERE stage_execution_id = $1 AND status IN ",
        unresolved_statuses!(),
        " ORDER BY created_at ASC"
    )))
    .bind(stage_execution_id)
    .fetch_all(reader)
    .await
    .context("list unresolved side_effects for stage")?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// List what forbids another attempt of a versioned release stage, whichever
/// attempt recorded it: an unresolved effect, or a commit or an archive that the
/// operator resolved without saying it never happened.
pub async fn list_blocking_release_retry_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    stage_id: &str,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(concat!(
        "WHERE run_id = $1
           AND stage_execution_id IN (SELECT id FROM stage_executions WHERE run_id = $1 AND stage_id = $2)
           AND (status IN ",
        unresolved_statuses!(),
        " OR (status = 'reconciled' AND effect_kind IN ('git_commit','build_archive')
              AND starts_with(idempotency_key, $3)))
         ORDER BY created_at ASC"
    )))
    .bind(run_id)
    .bind(stage_id)
    .bind(NATIVE_RELEASE_KEY_PREFIX)
    .fetch_all(&mut **tx)
    .await
    .context("list side_effects that block a release retry")?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// List unresolved effects for a run+target_key pair (cross-stage version-cutover check).
/// Used to enforce that no two stages create concurrent intent for the same target_key.
pub async fn list_unresolved_by_run_and_target_key(
    pool: &PgPool,
    run_id: &str,
    target_key: &str,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(concat!(
        "WHERE run_id = $1 AND target_key = $2 AND status IN ",
        unresolved_statuses!(),
        " ORDER BY created_at ASC"
    )))
    .bind(run_id)
    .bind(target_key)
    .fetch_all(pool)
    .await
    .context("list unresolved side_effects by run+target_key")?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// List up to `limit` unresolved effects across all runs (for GraphQL projection).
pub async fn list_unresolved(pool: &PgPool, limit: u32) -> Result<Vec<SideEffect>> {
    list_unresolved_page(pool, None, limit, None).await
}

fn unresolved_page_sql(scoped: bool, later: bool) -> &'static str {
    macro_rules! page {
        ($bounds:literal) => {
            concat!(
                select_side_effects!(concat!("WHERE status IN ", unresolved_statuses!())),
                $bounds,
                " ORDER BY created_at, id LIMIT $1"
            )
        };
    }
    // Include the row key so equal timestamps cannot skip an effect.
    match (scoped, later) {
        (false, false) => page!(""),
        (false, true) => page!(
            " AND (created_at,id)>((SELECT created_at FROM side_effects WHERE id=$2),$2)"),
        (true, false) => page!(" AND run_id=$2"),
        (true, true) => page!(
            " AND run_id=$2 AND (created_at,id)>((SELECT created_at FROM side_effects WHERE id=$3),$3)"),
    }
}

/// Public projections may need more candidates after filtering by the reader's
/// authorized sources. Use the durable row key to advance even across equal timestamps.
pub async fn list_unresolved_page(
    pool: &PgPool,
    run: Option<&str>,
    limit: u32,
    after: Option<&SideEffectId>,
) -> Result<Vec<SideEffect>> {
    let mut query = sqlx::query(unresolved_page_sql(run.is_some(), after.is_some()))
        .bind(i64::from(limit.clamp(1, 100)));
    if let Some(run) = run {
        query = query.bind(run);
    }
    if let Some(after) = after {
        query = query.bind(after.as_ref());
    }
    let rows = query.fetch_all(pool).await.context("list unresolved side_effects")?;
    rows.into_iter().map(parse_side_effect).collect()
}

#[cfg(test)]
#[path = "side_effect_page_tests.rs"]
mod side_effect_page_tests;

// ── CAS: executor start ───────────────────────────────────────────────────────

pub struct ExecutorStartCasParams<'a> {
    pub effect_id: &'a SideEffectId,
    pub owner_instance_id: &'a str,
    pub attempt_id: &'a SideEffectAttemptId,
    pub lease_acquired_at: DateTime<Utc>,
    pub lease_expires_at: DateTime<Utc>,
    pub deadline_at: Option<DateTime<Utc>>,
    pub now: DateTime<Utc>,
}

/// Atomically transition prepared → executing and insert the attempt row.
/// Returns Ok(true) if exactly one row was updated (CAS won), Ok(false) if
/// the CAS predicate did not match (row was raced or already executing).
pub async fn executor_start_cas(
    pool: &PgPool,
    params: &ExecutorStartCasParams<'_>,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.executor_start_cas").await?;

    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET status = 'executing',
               owner_instance_id = $1,
               lease_acquired_at = $2,
               lease_renewed_at = $2,
               lease_expires_at = $3,
               deadline_at = COALESCE($4, deadline_at),
               updated_at = $5
           WHERE id = $6
             AND status = 'prepared'
             AND (lease_expires_at IS NULL OR lease_expires_at < $5)
             AND external_write_attempted = 0"#,
    )
    .bind(params.owner_instance_id)
    .bind(params.lease_acquired_at.to_rfc3339())
    .bind(params.lease_expires_at.to_rfc3339())
    .bind(fmt_dt_opt(params.deadline_at))
    .bind(params.now.to_rfc3339())
    .bind(params.effect_id.as_ref())
    .execute(&mut **tx)
    .await
    .context("executor_start_cas update")?
    .rows_affected();

    if rows_updated != 1 {
        // CAS lost — do not insert attempt row, do not commit
        return Ok(false);
    }

    // Insert attempt row inside the same transaction
    sqlx::query(
        r#"INSERT INTO side_effect_attempts
               (id, side_effect_id, attempt_number, attempt_kind, owner_instance_id, started_at, deadline_at)
           SELECT $1, $2, COALESCE(MAX(attempt_number), 0) + 1, 'initial', $3, $4, $5
           FROM side_effect_attempts
           WHERE side_effect_id = $2"#,
    )
    .bind(params.attempt_id.as_ref())
    .bind(params.effect_id.as_ref())
    .bind(params.owner_instance_id)
    .bind(params.now.to_rfc3339())
    .bind(fmt_dt_opt(params.deadline_at))
    .execute(&mut **tx)
    .await
    .context("executor_start_cas insert attempt")?;

    tx.commit().await.context("executor_start_cas commit")?;
    Ok(true)
}

// ── CAS: lease renew ──────────────────────────────────────────────────────────

/// Returns Ok(true) if lease was renewed successfully.
pub async fn lease_renew_cas(
    pool: &PgPool,
    effect_id: &SideEffectId,
    owner_instance_id: &str,
    new_expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let mut command_tx=crate::writer::begin_repository_transaction(pool,"side_effects.lease_renew_cas").await?;
    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET lease_renewed_at = $1,
               lease_expires_at = $2,
               updated_at = $1
           WHERE id = $3
             AND status = 'executing'
             AND owner_instance_id = $4
             AND lease_expires_at >= $1"#,
    )
    .bind(now.to_rfc3339())
    .bind(new_expires_at.to_rfc3339())
    .bind(effect_id.as_ref())
    .bind(owner_instance_id)
    .execute(&mut **command_tx)
    .await
    .context("lease_renew_cas")?
    .rows_affected();
    command_tx.commit().await?;

    Ok(rows_updated == 1)
}

// ── CAS: executor settle ──────────────────────────────────────────────────────

pub struct ExecutorSettleCasParams<'a> {
    pub effect_id: &'a SideEffectId,
    pub owner_instance_id: &'a str,
    pub settlement_attempt_id: &'a SideEffectAttemptId,
    pub observed_lease_renewed_at: DateTime<Utc>,
    pub new_status: SideEffectStatus,
    pub observed_evidence_summary_json: Option<&'a str>,
    pub settlement_txn_id: &'a str,
    pub last_error_kind: Option<&'a str>,
    pub last_error: Option<&'a str>,
    pub now: DateTime<Utc>,
    pub settlement_source: &'a str,
    pub receipt_artifact_id: Option<&'a str>,
    pub decision_json: Option<&'a str>,
    pub decision_json_hash: Option<&'a str>,
    pub disposition_id: Option<&'a str>,
}

/// Settle an executing effect with strict CAS predicate.
/// Returns Ok(true) if settlement was applied, Ok(false) if CAS lost.
pub async fn executor_settle_cas(
    pool: &PgPool,
    params: &ExecutorSettleCasParams<'_>,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.executor_settle_cas").await?;
    let settled = executor_settle_cas_tx(&mut tx, params).await?;
    if !settled {
        return Ok(false);
    }
    tx.commit().await.context("executor_settle_cas commit")?;
    Ok(true)
}

pub async fn executor_settle_cas_tx(
    tx: &mut Transaction<'_, Postgres>,
    params: &ExecutorSettleCasParams<'_>,
) -> Result<bool> {
    let settlement_id = SideEffectSettlementId::new();
    let new_status_str = params.new_status.to_string();

    // Predicate is status-sensitive per proposal:
    // - executing: require matching owner, live lease (>= now), and matching lease_renewed_at
    // - externally_observed: require matching owner only (lease may have lapsed after external observation)
    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET status = $1,
               observed_evidence_summary_json = COALESCE($2, observed_evidence_summary_json),
               last_error_kind = $3,
               last_error = $4,
               settlement_txn_id = $5,
               updated_at = $6
           WHERE id = $7
             AND owner_instance_id = $8
             AND NOT EXISTS (
               SELECT 1 FROM side_effect_settlements WHERE side_effect_id = $7
             )
             AND (
               (status = 'executing'
                AND lease_expires_at::timestamptz >= $6::text::timestamptz
                AND lease_renewed_at = $9)
               OR
               (status = 'externally_observed')
             )"#,
    )
    .bind(&new_status_str)
    .bind(params.observed_evidence_summary_json)
    .bind(params.last_error_kind)
    .bind(params.last_error)
    .bind(params.settlement_txn_id)
    .bind(params.now.to_rfc3339())
    .bind(params.effect_id.as_ref())
    .bind(params.owner_instance_id)
    .bind(params.observed_lease_renewed_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("executor_settle_cas update")?
    .rows_affected();

    if rows_updated != 1 {
        return Ok(false);
    }

    // Update attempt row completion — verify the attempt belongs to this effect.
    // If zero rows are affected the attempt_id is wrong; roll back rather than
    // leaving the effect settled with no matching attempt record.
    let attempt_rows: u64 = sqlx::query(
        r#"UPDATE side_effect_attempts
           SET completed_at = $1,
               exit_status = $2,
               observed_evidence_summary_json = $3,
               error_kind = $4,
               error = $5
           WHERE id = $6
             AND side_effect_id = $7"#,
    )
    .bind(params.now.to_rfc3339())
    .bind(if params.new_status == SideEffectStatus::Settled {
        "succeeded"
    } else {
        "failed"
    })
    .bind(params.observed_evidence_summary_json)
    .bind(params.last_error_kind)
    .bind(params.last_error)
    .bind(params.settlement_attempt_id.as_ref())
    .bind(params.effect_id.as_ref())
    .execute(&mut **tx)
    .await
    .context("executor_settle_cas update attempt")?
    .rows_affected();

    if attempt_rows != 1 {
        // Attempt row does not match this effect — do not commit.
        return Ok(false);
    }

    // Insert settlement row
    sqlx::query(
        r#"INSERT INTO side_effect_settlements
               (id, side_effect_id, settlement_status, settlement_source,
                receipt_artifact_id, applied_at, applied_by,
                disposition_id, settlement_attempt_id, decision_json, decision_json_hash)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
    )
    .bind(settlement_id.as_ref())
    .bind(params.effect_id.as_ref())
    .bind(&new_status_str)
    .bind(params.settlement_source)
    .bind(params.receipt_artifact_id)
    .bind(params.now.to_rfc3339())
    .bind(params.owner_instance_id)
    .bind(params.disposition_id)
    .bind(params.settlement_attempt_id.as_ref())
    .bind(params.decision_json)
    .bind(params.decision_json_hash)
    .execute(&mut **tx)
    .await
    .context("executor_settle_cas insert settlement")?;

    Ok(true)
}

// ── CAS: executor failure (needs_reconciliation) ─────────────────────────────

/// Parameters for transitioning an executing effect to needs_reconciliation after
/// a release operation failure. Unlike executor_settle_cas, this does NOT insert
/// into side_effect_settlements because needs_reconciliation is not a terminal state
/// and is excluded from the settlement_status CHECK constraint.
pub struct ExecutorFailCasParams<'a> {
    pub effect_id: &'a SideEffectId,
    pub owner_instance_id: &'a str,
    pub attempt_id: &'a SideEffectAttemptId,
    pub observed_lease_renewed_at: DateTime<Utc>,
    pub last_error_kind: &'a str,
    pub last_error: &'a str,
    pub now: DateTime<Utc>,
}

/// Transition an executing effect to needs_reconciliation after a release failure.
/// Requires a live executing lease with the same owner and renewal.
/// Returns Ok(true) on success, Ok(false) if CAS lost (reaper already transitioned),
/// Err(e) on DB error.
pub async fn executor_fail_cas(
    pool: &PgPool,
    params: &ExecutorFailCasParams<'_>,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.executor_fail_cas").await?;
    let transitioned = executor_fail_cas_tx(&mut tx, params).await?;
    if !transitioned {
        return Ok(false);
    }
    tx.commit().await.context("executor_fail_cas commit")?;
    Ok(true)
}

pub async fn executor_fail_cas_tx(
    tx: &mut Transaction<'_, Postgres>,
    params: &ExecutorFailCasParams<'_>,
) -> Result<bool> {
    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET status = 'needs_reconciliation',
               last_error_kind = $1,
               last_error = $2,
               updated_at = $3
           WHERE id = $4
             AND status = 'executing'
             AND owner_instance_id = $5
             AND lease_expires_at::timestamptz >= $3::text::timestamptz
             AND COALESCE(lease_renewed_at, lease_acquired_at) = $6"#,
    )
    .bind(params.last_error_kind)
    .bind(params.last_error)
    .bind(params.now.to_rfc3339())
    .bind(params.effect_id.as_ref())
    .bind(params.owner_instance_id)
    .bind(params.observed_lease_renewed_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("executor_fail_cas update")?
    .rows_affected();

    if rows_updated != 1 {
        return Ok(false);
    }

    // Mark the attempt record as failed.
    sqlx::query(
        r#"UPDATE side_effect_attempts
           SET completed_at = $1,
               exit_status = 'failed',
               error_kind = $2,
               error = $3
           WHERE id = $4
             AND side_effect_id = $5"#,
    )
    .bind(params.now.to_rfc3339())
    .bind(params.last_error_kind)
    .bind(params.last_error)
    .bind(params.attempt_id.as_ref())
    .bind(params.effect_id.as_ref())
    .execute(&mut **tx)
    .await
    .context("executor_fail_cas update attempt")?;

    Ok(true)
}

// ── CAS: reaper transition ────────────────────────────────────────────────────

pub struct ReaperTransitionCasParams<'a> {
    pub effect_id: &'a SideEffectId,
    pub observed_status: SideEffectStatus,
    pub observed_owner: Option<&'a str>,
    pub observed_lease_renewed_at: Option<DateTime<Utc>>,
    /// Observed updated_at from the loaded row — used as CAS predicate for
    /// prepared/externally_observed transitions to prevent reaper/executor races.
    pub observed_updated_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
    pub last_error_kind: &'a str,
    pub last_error: &'a str,
}

/// Transition a stale/expired effect to needs_reconciliation via watchdog.
/// Returns Ok(true) if transition committed, Ok(false) if CAS predicate failed.
pub async fn reaper_transition_cas(
    pool: &PgPool,
    params: &ReaperTransitionCasParams<'_>,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.reaper_transition_cas").await?;

    let rows_updated: u64 = match params.observed_status {
        SideEffectStatus::Executing => sqlx::query(
            r#"UPDATE side_effects
                   SET status = 'needs_reconciliation',
                       last_error_kind = $1,
                       last_error = $2,
                       updated_at = $3
                   WHERE id = $4
                     AND status = 'executing'
                     AND owner_instance_id = $5
                     AND COALESCE(lease_renewed_at, lease_acquired_at) = $6
                     AND (lease_expires_at < $3 OR deadline_at < $3)"#,
        )
        .bind(params.last_error_kind)
        .bind(params.last_error)
        .bind(params.now.to_rfc3339())
        .bind(params.effect_id.as_ref())
        .bind(params.observed_owner)
        .bind(params.observed_lease_renewed_at.map(|t| t.to_rfc3339()))
        .execute(&mut **tx)
        .await
        .context("reaper_transition_cas executing")?
        .rows_affected(),
        SideEffectStatus::Prepared | SideEffectStatus::ExternallyObserved => {
            let expected_status = params.observed_status.to_string();
            let context = match params.observed_status {
                SideEffectStatus::Prepared => "reaper_transition_cas prepared",
                _ => "reaper_transition_cas externally_observed",
            };
            sqlx::query(
                r#"UPDATE side_effects
                   SET status = 'needs_reconciliation',
                       last_error_kind = $1,
                       last_error = $2,
                       updated_at = $3
                   WHERE id = $4
                     AND status = $5
                     AND updated_at = $6
                     AND deadline_at IS NOT NULL
                     AND deadline_at < $3"#,
            )
            .bind(params.last_error_kind)
            .bind(params.last_error)
            .bind(params.now.to_rfc3339())
            .bind(params.effect_id.as_ref())
            .bind(expected_status)
            .bind(params.observed_updated_at.to_rfc3339())
            .execute(&mut **tx)
            .await
            .context(context)?
            .rows_affected()
        }
        _ => {
            return Err(anyhow!(
                "reaper_transition_cas: invalid source status {}",
                params.observed_status
            ));
        }
    };

    if rows_updated != 1 {
        return Ok(false);
    }

    tx.commit().await.context("reaper_transition_cas commit")?;
    Ok(true)
}

// ── CAS: release before dispatch ──────────────────────────────────────────────

/// Resolve an abandoned release effect that was never dispatched and give up
/// its idempotency key, so a later attempt can record a new effect under it.
///
/// The status change fences the previous owner: `mark_external_write_started`
/// requires `executing`. The row trigger rejects a write based on a stale read,
/// so of a release and a concurrent dispatch only one commits.
pub async fn release_undispatched_cas(
    pool: &PgPool,
    effect_id: &SideEffectId,
    released_by: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.release_undispatched_cas")
            .await?;
    let released: u64 = sqlx::query(concat!(
        "UPDATE side_effects
           SET status = 'reconciled',
               idempotency_key = 'released:' || id || ':' || idempotency_key,
               last_error_kind = 'released_before_dispatch',
               last_error = 'watchdog: lease expired before the operation was dispatched',
               updated_at = $1
         WHERE id = $2
           AND status IN ('prepared', 'executing', 'needs_reconciliation')
           AND ",
        abandoned_before_dispatch!()
    ))
    .bind(now.to_rfc3339())
    .bind(effect_id.as_ref())
    .execute(&mut **tx)
    .await
    .context("release_undispatched_cas update")?
    .rows_affected();
    if released != 1 {
        return Ok(false);
    }

    sqlx::query(
        "UPDATE side_effect_attempts
            SET completed_at = $1, exit_status = 'aborted', error_kind = 'released_before_dispatch'
          WHERE side_effect_id = $2 AND completed_at IS NULL",
    )
    .bind(now.to_rfc3339())
    .bind(effect_id.as_ref())
    .execute(&mut **tx)
    .await
    .context("release_undispatched_cas close attempt")?;

    sqlx::query(
        "INSERT INTO side_effect_settlements
             (id, side_effect_id, settlement_status, settlement_source, applied_at, applied_by)
         VALUES ($1, $2, 'reconciled', 'watchdog', $3, $4)",
    )
    .bind(SideEffectSettlementId::new().as_ref())
    .bind(effect_id.as_ref())
    .bind(now.to_rfc3339())
    .bind(released_by)
    .execute(&mut **tx)
    .await
    .context("release_undispatched_cas insert settlement")?;

    tx.commit().await.context("release_undispatched_cas commit")?;
    Ok(true)
}

// ── MCP operator disposition ──────────────────────────────────────────────────

/// Transactional variant of `apply_operator_disposition` for use inside an
/// existing BEGIN IMMEDIATE write unit.
///
/// The caller is responsible for the transaction lifecycle (commit/rollback).
/// Returns the same `DispositionOutcome` values as the pool variant; the caller
/// must roll back and return the appropriate replay/denial response on
/// `AlreadyApplied`, `PayloadMismatch`, or `NotApplicable`.
pub async fn apply_operator_disposition_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    effect_id: &SideEffectId,
    new_status: SideEffectStatus,
    settlement_source: &str,
    disposition_id: &str,
    decision_json: &str,
    decision_json_hash: &str,
    applied_by: &str,
    now: DateTime<Utc>,
) -> Result<DispositionOutcome> {
    // Check for an existing settlement with this disposition_id.
    let existing: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        r#"SELECT side_effect_id, settlement_status, decision_json_hash, decision_json
           FROM side_effect_settlements
           WHERE disposition_id = $1"#,
    )
    .bind(disposition_id)
    .fetch_optional(&mut **tx)
    .await
    .context("apply_operator_disposition_tx: check existing")?;

    if let Some((existing_side_effect_id, _, existing_hash, existing_text)) = existing {
        if existing_side_effect_id != effect_id.as_ref() {
            return Ok(DispositionOutcome::PayloadMismatch);
        }
        if existing_hash == decision_json_hash && existing_text.as_deref() == Some(decision_json) {
            return Ok(DispositionOutcome::AlreadyApplied);
        } else {
            return Ok(DispositionOutcome::PayloadMismatch);
        }
    }

    // A late replay of a decision that a newer one replaced must not come back.
    let was_replaced: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM command_journal WHERE id = $1)")
            .bind(replaced_settlement_journal_id(disposition_id))
            .fetch_one(&mut **tx)
            .await
            .context("apply_operator_disposition_tx: check replaced decisions")?;
    if was_replaced {
        return Ok(DispositionOutcome::NotApplicable);
    }

    let Some(effect) = find_by_id_conn(&mut *tx, effect_id).await? else {
        return Ok(DispositionOutcome::NotApplicable);
    };
    let frees_key = effect
        .decision_frees_key(&new_status, decision_json)
        .map_err(anyhow::Error::msg)?;

    let new_status_str = new_status.to_string();

    // The row keeps its history under a retired key, and a later attempt of the
    // stage records a new effect under the original one.
    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET status = $1,
               updated_at = $2,
               idempotency_key = CASE WHEN $4 THEN 'released:' || id || ':' || idempotency_key
                                      ELSE idempotency_key END
           WHERE id = $3
             AND status IN ('needs_reconciliation', 'conflict', 'unrecoverable')"#,
    )
    .bind(&new_status_str)
    .bind(now.to_rfc3339())
    .bind(effect_id.as_ref())
    .bind(frees_key)
    .execute(&mut **tx)
    .await
    .context("apply_operator_disposition_tx: update")?
    .rows_affected();

    if rows_updated != 1 {
        return Ok(DispositionOutcome::NotApplicable);
    }

    // The effect was unresolved, so a settlement it already has is not final: an
    // operator marked it conflict or unrecoverable, or its evidence failed later.
    let replaced = journal_replaced_settlement_tx(tx, &effect.id, disposition_id, applied_by, now).await?;
    let record = if replaced.is_some() {
        // The receipt and the attempt still describe what the executor recorded.
        r#"UPDATE side_effect_settlements
           SET settlement_status = $3, settlement_source = $4, applied_at = $5, applied_by = $6,
               disposition_id = $7, decision_json = $8, decision_json_hash = $9
           WHERE id = $1 AND side_effect_id = $2"#
    } else {
        r#"INSERT INTO side_effect_settlements
               (id, side_effect_id, settlement_status, settlement_source,
                applied_at, applied_by, disposition_id, decision_json, decision_json_hash)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#
    };
    sqlx::query(record)
        .bind(replaced.unwrap_or_else(|| SideEffectSettlementId::new().to_string()))
        .bind(effect_id.as_ref())
        .bind(&new_status_str)
        .bind(settlement_source)
        .bind(now.to_rfc3339())
        .bind(applied_by)
        .bind(disposition_id)
        .bind(decision_json)
        .bind(decision_json_hash)
        .execute(&mut **tx)
        .await
        .context("apply_operator_disposition_tx: record settlement")?;

    Ok(DispositionOutcome::Applied)
}

/// One journal entry per replaced decision, found by the decision it replaced.
fn replaced_settlement_journal_id(decision: &str) -> String {
    format!("replaced-settlement:{decision}")
}

/// The ledger keeps one settlement per effect. Before a newer decision takes its
/// place, copy the whole row to the command journal. Returns the row's ID, if any.
async fn journal_replaced_settlement_tx(
    tx: &mut Transaction<'_, Postgres>,
    effect_id: &SideEffectId,
    replaced_by: &str,
    applied_by: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT to_jsonb(s)::text FROM side_effect_settlements s WHERE side_effect_id = $1",
    )
    .bind(effect_id.as_ref())
    .fetch_optional(&mut **tx)
    .await
    .context("read replaced settlement")?;
    let Some(row) = row else { return Ok(None) };
    let settlement: serde_json::Value = serde_json::from_str(&row)?;
    let id = settlement["id"].as_str().context("replaced settlement has no ID")?.to_owned();
    // An executor's settlement carries no decision ID.
    let journal_id = replaced_settlement_journal_id(settlement["disposition_id"].as_str().unwrap_or(&id));
    let payload = serde_json::json!({
        "effect_id": effect_id.as_ref(),
        "replaced_by_disposition_id": replaced_by,
        "settlement": settlement,
    });
    super::command_journal::record_tx(
        tx,
        &journal_id,
        "SideEffectSettlementReplaced",
        &payload.to_string(),
        None,
        now,
        None,
        Some(applied_by),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await?;
    super::command_journal::complete_entry_tx(tx, &journal_id, now).await?;
    Ok(Some(id))
}

/// Apply an operator disposition to a needs_reconciliation/conflict/unrecoverable effect.
/// Enforces disposition_id idempotency: same id + same payload → idempotent success.
/// A new decision on an effect that is still unresolved replaces the earlier one.
pub async fn apply_operator_disposition(
    pool: &PgPool,
    effect_id: &SideEffectId,
    new_status: SideEffectStatus,
    settlement_source: &str,
    disposition_id: &str,
    decision_json: &str,
    decision_json_hash: &str,
    applied_by: &str,
    now: DateTime<Utc>,
) -> Result<DispositionOutcome> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "side_effects.apply_operator_disposition")
            .await?;
    let outcome = apply_operator_disposition_tx(
        &mut tx,
        effect_id,
        new_status,
        settlement_source,
        disposition_id,
        decision_json,
        decision_json_hash,
        applied_by,
        now,
    )
    .await?;
    if outcome == DispositionOutcome::Applied {
        tx.commit()
            .await
            .context("apply_operator_disposition commit")?;
    }
    Ok(outcome)
}

#[derive(Debug, Eq, PartialEq)]
pub enum DispositionOutcome {
    Applied,
    AlreadyApplied,
    PayloadMismatch,
    NotApplicable,
}

// ── Attempt helpers ───────────────────────────────────────────────────────────

pub async fn list_attempts(
    pool: &PgPool,
    effect_id: &SideEffectId,
) -> Result<Vec<SideEffectAttempt>> {
    let rows = sqlx::query(
        r#"SELECT id, side_effect_id, attempt_number, attempt_kind,
                  owner_instance_id, started_at, completed_at, deadline_at,
                  exit_status, stdout_path, stderr_path, trace_path,
                  observed_evidence_summary_json, error_kind, error
           FROM side_effect_attempts
           WHERE side_effect_id = $1
           ORDER BY attempt_number ASC"#,
    )
    .bind(effect_id.as_ref())
    .fetch_all(pool)
    .await
    .context("list attempts")?;

    rows.into_iter()
        .map(|row| {
            Ok(SideEffectAttempt {
                id: SideEffectAttemptId::from_string(row.try_get::<String, _>("id")?),
                side_effect_id: SideEffectId::from_str(row.try_get::<&str, _>("side_effect_id")?),
                attempt_number: row.try_get("attempt_number")?,
                attempt_kind: row.try_get("attempt_kind")?,
                owner_instance_id: row.try_get("owner_instance_id")?,
                started_at: parse_dt(row.try_get("started_at")?)?,
                completed_at: parse_dt_opt(row.try_get("completed_at")?)?,
                deadline_at: parse_dt_opt(row.try_get("deadline_at")?)?,
                exit_status: row.try_get("exit_status")?,
                stdout_path: row.try_get("stdout_path")?,
                stderr_path: row.try_get("stderr_path")?,
                trace_path: row.try_get("trace_path")?,
                observed_evidence_summary_json: row.try_get("observed_evidence_summary_json")?,
                error_kind: row.try_get("error_kind")?,
                error: row.try_get("error")?,
            })
        })
        .collect()
}

// ── Count helpers ─────────────────────────────────────────────────────────────

/// Mark the effect as having started an external write.
/// Requires a live lease and deadline, executing status, matching owner, no prior write,
/// and no existing settlement. Returns Ok(false) on CAS miss (caller must abort).
pub async fn mark_external_write_started<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    effect_id: &SideEffectId,
    owner_instance_id: &str,
    started_at: DateTime<Utc>,
) -> Result<bool> {
    let rows_updated: u64 = sqlx::query(
        r#"UPDATE side_effects
           SET external_write_started_at = $1,
               external_write_attempted = 1,
               updated_at = $1
           WHERE id = $2
             AND status = 'executing'
             AND owner_instance_id = $3
             AND external_write_attempted = 0
             AND lease_expires_at::timestamptz > GREATEST($1::text::timestamptz, clock_timestamp())
             AND (deadline_at IS NULL OR deadline_at::timestamptz > GREATEST($1::text::timestamptz, clock_timestamp()))
             AND NOT EXISTS (
               SELECT 1 FROM side_effect_settlements WHERE side_effect_id = $2
             )"#,
    )
    .bind(started_at.to_rfc3339())
    .bind(effect_id.as_ref())
    .bind(owner_instance_id)
    .execute(executor)
    .await
    .context("mark_external_write_started")?
    .rows_affected();
    Ok(rows_updated == 1)
}

/// Fetch side effects that need startup/watchdog recovery.
///
/// This intentionally covers every crash window P078 cares about:
/// - `prepared`: intent was recorded but executor never acquired/finished work
/// - `executing`: executor lease/deadline expired
/// - `externally_observed`: external write happened but settlement did not complete
/// - `needs_reconciliation`: only a release effect that was never dispatched
///
/// Recovery takes each of these out of the result. A verified settled effect
/// would stay in it for good and use up the limit, so `list_settled_evidence`
/// pages through those separately.
pub async fn list_watchdog_recovery_candidates(
    pool: &PgPool,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(concat!(
        "WHERE status IN ",
        unresolved_statuses!(),
        " AND ((
               status = 'executing'
               AND (lease_expires_at < $1 OR deadline_at < $1)
             )
              OR (
               status IN ('prepared', 'externally_observed')
               AND deadline_at IS NOT NULL
               AND deadline_at < $1
             )
              OR (status = 'needs_reconciliation' AND ",
        abandoned_before_dispatch!(),
        "))
           ORDER BY updated_at ASC
           LIMIT $2"
    )))
    .bind(now.to_rfc3339())
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list watchdog recovery side_effect candidates")?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// Page through settled effects with evidence, in id order.
pub async fn list_settled_evidence(
    pool: &PgPool,
    after: Option<&SideEffectId>,
    limit: i64,
) -> Result<Vec<SideEffect>> {
    let rows = sqlx::query(select_side_effects!(
        "WHERE status = 'settled'
           AND observed_evidence_summary_json IS NOT NULL
           AND ($1::text IS NULL OR id > $1)
         ORDER BY id
         LIMIT $2"
    ))
    .bind(after.map(AsRef::<str>::as_ref))
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list settled side_effect evidence")?;

    rows.into_iter().map(parse_side_effect).collect()
}

/// Mark a previously settled side effect as needing operator reconciliation
/// because its evidence manifest or referenced files failed startup verification.
pub async fn mark_settled_evidence_failed(
    pool: &PgPool,
    effect_id: &SideEffectId,
    observed_updated_at: DateTime<Utc>,
    last_error_kind: &str,
    last_error: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let mut command_tx=crate::writer::begin_repository_transaction(pool,"side_effects.mark_settled_evidence_failed").await?;
    let rows_updated = sqlx::query(
        r#"UPDATE side_effects
           SET status = 'needs_reconciliation',
               last_error_kind = $1,
               last_error = $2,
               updated_at = $3
           WHERE id = $4
             AND status = 'settled'
             AND updated_at = $5"#,
    )
    .bind(last_error_kind)
    .bind(last_error)
    .bind(now.to_rfc3339())
    .bind(effect_id.as_ref())
    .bind(observed_updated_at.to_rfc3339())
    .execute(&mut **command_tx)
    .await
    .context("mark settled side_effect evidence failed")?
    .rows_affected();
    command_tx.commit().await?;

    Ok(rows_updated == 1)
}
