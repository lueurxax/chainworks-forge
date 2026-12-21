//! P083: Command idempotency lease repository.
//!
//! Implements acquire/replay/commit/fail/abandon for the command_idempotency
//! table and alias lookup for command_request_aliases.
//! Per command_idempotency_contract_v1: at most one active lease per
//! (principal_id, request_id) and at most one active committed/pending lease
//! per (principal_id, command, intent_hash).
//!
//! INVARIANT (P083-SEC-L1): Every caller must supply a principal_id that
//! exactly matches the authenticated principal from the request context.
//! Passing a caller-supplied or unauthenticated principal_id is a security
//! violation — it allows one principal to acquire or replay leases belonging
//! to another. The principal_id MUST be resolved from the verified auth
//! context before any call to this module's functions.
//!
//! Operator preflights read a single PostgreSQL snapshot. The writer still
//! acquires or reacquires the lease inside the decision transaction.

use super::command_journal::postgres;
use anyhow::{Context, Result};
use chrono::Utc;
use sqlx::{Row, Postgres, PgPool, Transaction};

/// A row from the command_idempotency table.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommandIdempotencyLease {
    pub principal_id: String,
    pub request_id: String,
    pub command: String,
    pub intent_hash: String,
    pub lease_generation: i64,
    pub lease_state: String,
    pub acquired_at: String,
    pub expires_at: String,
    pub committed_at: Option<String>,
    pub outcome_json: Option<String>,
    pub failure_code: Option<String>,
}

/// A row from the command_request_aliases table.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommandRequestAlias {
    pub principal_id: String,
    pub command: String,
    pub intent_hash: String,
    pub request_id: String,
    pub canonical_request_id: String,
    pub created_at: String,
}

fn map_lease(r: sqlx::postgres::PgRow) -> CommandIdempotencyLease {
    CommandIdempotencyLease {
        principal_id: r.get("principal_id"),
        request_id: r.get("request_id"),
        command: r.get("command"),
        intent_hash: r.get("intent_hash"),
        lease_generation: r.get("lease_generation"),
        lease_state: r.get("lease_state"),
        acquired_at: r.get("acquired_at"),
        expires_at: r.get("expires_at"),
        committed_at: r.get("committed_at"),
        outcome_json: r.get("outcome_json"),
        failure_code: r.get("failure_code"),
    }
}

const LEASE_SELECT: &str = r#"SELECT principal_id, request_id, command, intent_hash,
       lease_generation, lease_state, acquired_at, expires_at,
       committed_at, outcome_json, failure_code
  FROM command_idempotency"#;

pub struct OperatorLeases {
    pub active: Option<CommandIdempotencyLease>,
    pub committed: Option<CommandIdempotencyLease>,
    pub failed: Option<CommandIdempotencyLease>,
}

/// Resolve all possible outcomes of a request in a single owner snapshot.
pub async fn operator_leases(
    pool: &PgPool,
    principal: &str,
    request: &str,
    command: &str,
    intent: &str,
) -> Result<OperatorLeases> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::leases(
            &store,
            principal,
            Some(request),
            Some(command),
            Some(intent),
        )
        .await;
    }
    Ok(OperatorLeases {
        active: find_active_by_request(pool, principal, request).await?,
        committed: find_committed_by_intent(pool, principal, command, intent).await?,
        failed: if command == "approvals.resolve" {
            find_failed_by_intent(pool, principal, command, intent).await?
        } else {
            None
        },
    })
}

/// Find the active (pending/committed/failed) lease for a (principal_id, request_id) pair.
pub async fn find_active_by_request(
    pool: &PgPool,
    principal_id: &str,
    request_id: &str,
) -> Result<Option<CommandIdempotencyLease>> {
    if let Some(store) = postgres::owner(pool).await? {
        return Ok(
            postgres::leases(&store, principal_id, Some(request_id), None, None)
                .await?
                .active,
        );
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LEASE_SELECT} WHERE principal_id = $1 AND request_id = $2
         AND lease_state IN ('pending','committed','failed')"
    )))
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .context("command_idempotency: find_active_by_request")?;
    Ok(row.map(map_lease))
}

/// Find the active committed lease for a (principal_id, command, intent_hash).
/// Returns None if no committed lease exists for this intent.
pub async fn find_committed_by_intent(
    pool: &PgPool,
    principal_id: &str,
    command: &str,
    intent_hash: &str,
) -> Result<Option<CommandIdempotencyLease>> {
    if let Some(store) = postgres::owner(pool).await? {
        return Ok(
            postgres::leases(&store, principal_id, None, Some(command), Some(intent_hash))
                .await?
                .committed,
        );
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LEASE_SELECT} WHERE principal_id = $1 AND command = $2
         AND intent_hash = $3 AND lease_state = 'committed'
         AND lease_state IN ('pending','committed')"
    )))
    .bind(principal_id)
    .bind(command)
    .bind(intent_hash)
    .fetch_optional(pool)
    .await
    .context("command_idempotency: find_committed_by_intent")?;
    Ok(row.map(map_lease))
}

/// Find the most recent failed terminal lease for a (principal_id, command, intent_hash).
///
/// Per P083-HARDEN-007 (failed-terminal retry policy): acquisition must check this before
/// allowing a new same-intent lease for commands whose retry_allowed is Never.
/// Returns None if no failed lease exists for this intent.
pub async fn find_failed_by_intent(
    pool: &PgPool,
    principal_id: &str,
    command: &str,
    intent_hash: &str,
) -> Result<Option<CommandIdempotencyLease>> {
    if let Some(store) = postgres::owner(pool).await? {
        return Ok(
            postgres::leases(&store, principal_id, None, Some(command), Some(intent_hash))
                .await?
                .failed,
        );
    }
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LEASE_SELECT} WHERE principal_id = $1 AND command = $2
         AND intent_hash = $3 AND lease_state = 'failed'
         ORDER BY lease_generation DESC LIMIT 1"
    )))
    .bind(principal_id)
    .bind(command)
    .bind(intent_hash)
    .fetch_optional(pool)
    .await
    .context("command_idempotency: find_failed_by_intent")?;
    Ok(row.map(map_lease))
}

/// Acquire a new pending lease. Uses INSERT OR FAIL so concurrent races
/// surface as a unique constraint error (IDEMPOTENCY_IN_FLIGHT).
/// Returns Ok(true) on success, Ok(false) on unique constraint violation.
pub async fn acquire(
    pool: &PgPool,
    principal_id: &str,
    request_id: &str,
    command: &str,
    intent_hash: &str,
    lease_generation: i64,
    expires_at: &str,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "command.IdempotencyAcquire").await?;
    let changed = acquire_tx(
        &mut tx,
        principal_id,
        request_id,
        command,
        intent_hash,
        lease_generation,
        expires_at,
    )
    .await?;
    tx.commit().await?;
    Ok(changed)
}

/// Acquire inside a caller-owned transaction.
pub async fn acquire_tx(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: &str,
    request_id: &str,
    command: &str,
    intent_hash: &str,
    lease_generation: i64,
    expires_at: &str,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    // A conflicting claim is a normal negative result. Undo the
    // statement's failed transaction state before returning to the writer.
    let mut claim = sqlx::Acquire::begin(&mut **tx).await?;
    let result = sqlx::query(
        r#"INSERT INTO command_idempotency
           (principal_id, request_id, command, intent_hash,
            lease_generation, lease_state, acquired_at, expires_at)
           SELECT $1, $2, $3, $4, $5, 'pending', $6, $7
             WHERE NOT EXISTS (SELECT 1 FROM command_request_aliases
                 WHERE principal_id=$1 AND request_id=$2)"#,
    )
    .bind(principal_id)
    .bind(request_id)
    .bind(command)
    .bind(intent_hash)
    .bind(lease_generation)
    .bind(&now)
    .bind(expires_at)
    .execute(&mut *claim)
    .await;

    match result {
        Ok(insert) => {
            claim.commit().await?;
            Ok(insert.rows_affected() == 1)
        }
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            claim.rollback().await?;
            Ok(false)
        }
        Err(e) => Err(e).context("command_idempotency: acquire_tx"),
    }
}

/// Commit a pending lease with the terminal outcome JSON.
/// Only updates rows still in 'pending' state to prevent double-commit races.
pub async fn commit(
    pool: &PgPool,
    principal_id: &str,
    request_id: &str,
    lease_generation: i64,
    outcome_json: &str,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "command.IdempotencyCommit").await?;
    let changed = commit_tx(
        &mut tx,
        principal_id,
        request_id,
        lease_generation,
        outcome_json,
    )
    .await?;
    tx.commit().await?;
    Ok(changed)
}

/// Commit a pending lease inside a caller-owned transaction.
/// Per command_idempotency_contract_v1 transaction_rule: acquisition, side-effect writes,
/// and terminal outcome commit must happen in one command transaction.
pub async fn commit_tx(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: &str,
    request_id: &str,
    lease_generation: i64,
    outcome_json: &str,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let rows = sqlx::query(
        r#"UPDATE command_idempotency
           SET lease_state = 'committed', committed_at = $1, outcome_json = $2
           WHERE principal_id = $3 AND request_id = $4
             AND lease_generation = $5 AND lease_state = 'pending'"#,
    )
    .bind(&now)
    .bind(outcome_json)
    .bind(principal_id)
    .bind(request_id)
    .bind(lease_generation)
    .execute(&mut **tx)
    .await
    .context("command_idempotency: commit_tx")?;
    Ok(rows.rows_affected() > 0)
}

/// Mark a pending lease as failed with a failure_code.
pub async fn fail_lease(
    pool: &PgPool,
    principal_id: &str,
    request_id: &str,
    lease_generation: i64,
    failure_code: &str,
) -> Result<bool> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "command.IdempotencyFail").await?;
    let changed = fail_lease_tx(
        &mut tx,
        principal_id,
        request_id,
        lease_generation,
        failure_code,
    )
    .await?;
    tx.commit().await?;
    Ok(changed)
}

/// Mark a pending lease as failed inside a caller-owned transaction.
/// Per command_idempotency_contract_v1 transaction_rule: failure must be recorded atomically
/// with the command journal fail entry in one command transaction.
pub async fn fail_lease_tx(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: &str,
    request_id: &str,
    lease_generation: i64,
    failure_code: &str,
) -> Result<bool> {
    let rows = sqlx::query(
        r#"UPDATE command_idempotency
           SET lease_state = 'failed', failure_code = $1
           WHERE principal_id = $2 AND request_id = $3
             AND lease_generation = $4 AND lease_state = 'pending'"#,
    )
    .bind(failure_code)
    .bind(principal_id)
    .bind(request_id)
    .bind(lease_generation)
    .execute(&mut **tx)
    .await
    .context("command_idempotency: fail_lease_tx")?;
    Ok(rows.rows_affected() > 0)
}

/// A command that acquired a lease must never commit a failed journal
/// or a terminal decision if the matching lease was not closed with it.
pub async fn fail_operator_tx(
    tx: &mut Transaction<'_, Postgres>,
    principal: &str,
    request: &str,
    generation: i64,
    code: &str,
) -> Result<()> {
    anyhow::ensure!(
        fail_lease_tx(tx, principal, request, generation, code).await?,
        "operator lost its command lease"
    );
    Ok(())
}

/// Abandon a lease (move to 'abandoned'). Used for TTL expiry or explicit cancel.
/// May update pending, failed, or committed rows.
pub async fn abandon(
    pool: &PgPool,
    principal_id: &str,
    request_id: &str,
    lease_generation: i64,
) -> Result<bool> {
    let rows = crate::execute_repository_write!(
        pool,
        "command.IdempotencyAbandon",
        sqlx::query(
            r#"UPDATE command_idempotency
           SET lease_state = 'abandoned'
           WHERE principal_id = $1 AND request_id = $2
             AND lease_generation = $3 AND lease_state != 'abandoned'"#,
        )
        .bind(principal_id)
        .bind(request_id)
        .bind(lease_generation)
    )
    .context("command_idempotency: abandon")?;
    Ok(rows.rows_affected() > 0)
}

/// Expire pending leases whose expires_at is before now.
/// Returns the number of leases moved to 'abandoned'.
pub async fn expire_stale(pool: &PgPool) -> Result<u64> {
    let now = Utc::now().to_rfc3339();
    let rows = crate::execute_repository_write!(
        pool,
        "command.IdempotencyExpire",
        sqlx::query(
            r#"UPDATE command_idempotency
           SET lease_state = 'abandoned'
           WHERE lease_state = 'pending' AND expires_at < $1"#,
        )
        .bind(&now)
    )
    .context("command_idempotency: expire_stale")?;
    Ok(rows.rows_affected())
}

/// CAS reacquire for an expired pending lease.
/// Per command_idempotency_contract_v1 recovery rule "pending_expired_no_side_effect_receipt":
/// mark the prior generation abandoned and acquire generation+1 in one transaction.
///
/// Returns Ok(Some(new_generation)) if the expired pending lease was found and reacquired.
/// Returns Ok(None) if no expired pending lease exists for (principal_id, request_id).
/// The caller must verify `expires_at < now` before calling this — the function rechecks
/// inside the transaction to avoid TOCTOU races, but the caller should pre-filter.
pub async fn reacquire_expired_tx(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: &str,
    request_id: &str,
    command: &str,
    intent_hash: &str,
    new_expires_at: &str,
) -> Result<Option<i64>> {
    let now = Utc::now().to_rfc3339();

    // Find the pending expired row — must re-check lease_state and expires_at atomically
    // inside the transaction to prevent concurrent reacquire races.
    let row: Option<i64> = sqlx::query_scalar(
        r#"SELECT lease_generation FROM command_idempotency
           WHERE principal_id = $1 AND request_id = $2
             AND lease_state = 'pending' AND expires_at < $3 AND command=$4 AND intent_hash=$5
           LIMIT 1"#,
    )
    .bind(principal_id)
    .bind(request_id)
    .bind(&now)
    .bind(command)
    .bind(intent_hash)
    .fetch_optional(&mut **tx)
    .await
    .context("command_idempotency: reacquire_expired_tx select")?;

    let Some(old_generation) = row else {
        return Ok(None);
    };

    let abandoned = sqlx::query(
        r#"UPDATE command_idempotency
           SET lease_state = 'abandoned'
           WHERE principal_id = $1 AND request_id = $2
             AND lease_generation = $3 AND lease_state = 'pending'"#,
    )
    .bind(principal_id)
    .bind(request_id)
    .bind(old_generation)
    .execute(&mut **tx)
    .await
    .context("command_idempotency: reacquire_expired_tx abandon")?;

    anyhow::ensure!(abandoned.rows_affected() == 1, "command_lease_changed");
    let new_generation = old_generation
        .checked_add(1)
        .context("command_lease_generation_overflow")?;
    let acquired_at = Utc::now().to_rfc3339();

    // Insert new pending row with incremented generation.
    let result = sqlx::query(
        r#"INSERT INTO command_idempotency
           (principal_id, request_id, command, intent_hash,
            lease_generation, lease_state, acquired_at, expires_at)
           VALUES ($1, $2, $3, $4, $5, 'pending', $6, $7)"#,
    )
    .bind(principal_id)
    .bind(request_id)
    .bind(command)
    .bind(intent_hash)
    .bind(new_generation)
    .bind(&acquired_at)
    .bind(new_expires_at)
    .execute(&mut **tx)
    .await;

    match result {
        Ok(_) => Ok(Some(new_generation)),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            anyhow::bail!(
                "command_idempotency: reacquire_expired_tx: unique violation on generation {}",
                new_generation
            )
        }
        Err(e) => Err(e).context("command_idempotency: reacquire_expired_tx insert"),
    }
}

// ── request aliases ──────────────────────────────────────────────────────────

/// Insert a command_request_aliases row mapping a replacement request_id
/// to the canonical_request_id for same-intent replay.
pub async fn insert_alias(
    pool: &PgPool,
    principal_id: &str,
    command: &str,
    intent_hash: &str,
    request_id: &str,
    canonical_request_id: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    if crate::session_store::get(pool).is_some() {
        if let Some(existing) =
            find_canonical_by_alias(pool, principal_id, command, intent_hash, request_id).await?
        {
            anyhow::ensure!(
                existing == canonical_request_id,
                "REQUEST_INTENT_MISMATCH: alias changed"
            );
            return Ok(());
        }
    }
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "command.IdempotencyAlias").await?;
    if crate::session_store::get(pool).is_some() {
        let eligible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM command_idempotency WHERE principal_id=$1
                AND request_id=$2 AND command=$3 AND intent_hash=$4 AND lease_state='committed')
                AND NOT EXISTS(SELECT 1 FROM command_idempotency WHERE principal_id=$1
                AND request_id=$5 AND lease_state<>'abandoned')
                AND NOT EXISTS(SELECT 1 FROM command_request_aliases WHERE principal_id=$1
                AND request_id=$5 AND (command<>$3 OR intent_hash<>$4 OR canonical_request_id<>$2))"
        ).bind(principal_id).bind(canonical_request_id).bind(command).bind(intent_hash)
        .bind(request_id).fetch_one(&mut **tx).await?;
        anyhow::ensure!(eligible, "REQUEST_INTENT_MISMATCH: alias identity changed");
    }
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS principal_id, ($2)::text AS command, ($3)::text AS intent_hash, ($4)::text AS request_id, ($5)::text AS canonical_request_id, ($6)::text AS created_at
)
INSERT INTO command_request_aliases (principal_id,command,intent_hash,request_id,canonical_request_id,created_at)
    SELECT excluded.principal_id,excluded.command,excluded.intent_hash,excluded.request_id,excluded.canonical_request_id,excluded.created_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM command_request_aliases WHERE (command_request_aliases.principal_id=excluded.principal_id AND command_request_aliases.command=excluded.command AND command_request_aliases.intent_hash=excluded.intent_hash AND command_request_aliases.request_id=excluded.request_id))"#,
    )
    .bind(principal_id)
    .bind(command)
    .bind(intent_hash)
    .bind(request_id)
    .bind(canonical_request_id)
    .bind(&now)
    .execute(&mut **tx)
    .await
    .context("command_idempotency: insert_alias")?;
    tx.commit().await?;
    Ok(())
}

/// Look up the canonical_request_id for a given alias.
pub async fn find_canonical_by_alias(
    pool: &PgPool,
    principal_id: &str,
    command: &str,
    intent_hash: &str,
    request_id: &str,
) -> Result<Option<String>> {
    if let Some(store) = postgres::owner(pool).await? {
        let key = serde_json::to_string(&(principal_id, command, intent_hash, request_id))?;
        let row: Option<CommandRequestAlias> =
            postgres::by_key(&store, "control_command_request_aliases", &key).await?;
        return Ok(row.map(|alias| alias.canonical_request_id));
    }
    let row: Option<String> = sqlx::query_scalar(
        r#"SELECT canonical_request_id FROM command_request_aliases
           WHERE principal_id = $1 AND command = $2
             AND intent_hash = $3 AND request_id = $4"#,
    )
    .bind(principal_id)
    .bind(command)
    .bind(intent_hash)
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .context("command_idempotency: find_canonical_by_alias")?;
    Ok(row)
}
