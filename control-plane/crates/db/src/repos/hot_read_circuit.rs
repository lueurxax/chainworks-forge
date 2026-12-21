use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Row, PgPool};

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum CircuitStatus {
    Closed,
    Open,
    HalfOpen,
}

impl CircuitStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::HalfOpen => "half_open",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "closed" => Ok(Self::Closed),
            "open" => Ok(Self::Open),
            "half_open" => Ok(Self::HalfOpen),
            _ => Err(anyhow::anyhow!("unknown circuit status: {}", s)),
        }
    }
}

pub async fn get_circuit_state(
    pool: &PgPool,
    governed_surface: &str,
) -> Result<(CircuitStatus, i32, i32, Option<i64>, Option<i64>, bool)> {
    let row = sqlx::query(
        "SELECT circuit_status, consecutive_successes, consecutive_failures, last_opened_at_ms, retry_after_ms, would_open FROM hot_read_circuit_states WHERE governed_surface = $1"
    )
    .bind(governed_surface)
    .fetch_optional(pool)
    .await?;

    if let Some(row) = row {
        let status: String = row.get("circuit_status");
        let successes: i32 = row.try_get::<i64, _>("consecutive_successes")?.try_into()?;
        let failures: i32 = row.try_get::<i64, _>("consecutive_failures")?.try_into()?;
        let last_opened: Option<i64> = row.get("last_opened_at_ms");
        let retry_after: Option<i64> = row.get("retry_after_ms");
        let would_open: i64 = row.try_get("would_open")?;
        Ok((
            CircuitStatus::from_str(&status)?,
            successes,
            failures,
            last_opened,
            retry_after,
            would_open != 0,
        ))
    } else {
        Ok((CircuitStatus::Closed, 0, 0, None, None, false))
    }
}

/// Returns (total_requests, total_would_open, last_state_change_at_ms, first_observed_at_ms) for
/// observe-to-enforce promotion budget evaluation.
pub async fn get_promotion_budget(
    pool: &PgPool,
    governed_surface: &str,
) -> Result<(i64, i64, Option<i64>, Option<i64>)> {
    let row = sqlx::query(
        "SELECT total_requests, total_would_open, last_state_change_at_ms, first_observed_at_ms FROM hot_read_circuit_states WHERE governed_surface = $1"
    )
    .bind(governed_surface)
    .fetch_optional(pool)
    .await?;

    if let Some(row) = row {
        Ok((
            row.get::<i64, _>("total_requests"),
            row.get::<i64, _>("total_would_open"),
            row.get::<Option<i64>, _>("last_state_change_at_ms"),
            row.get::<Option<i64>, _>("first_observed_at_ms"),
        ))
    } else {
        Ok((0, 0, None, None))
    }
}

pub async fn record_violation(
    pool: &PgPool,
    governed_surface: &str,
    violation_kind: &str,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let violation_kind = public_violation_kind(violation_kind);
    let (status, _, failures, _, _, _) = get_circuit_state(pool, governed_surface).await?;

    let next_failures = failures + 1;
    let (next_status, next_last_opened, next_retry_after, circuit_opened) = if next_failures >= 3 {
        // Open circuit and set backoff (30s)
        crate::metrics::increment_counter("hot_read_circuit_open_total");
        (CircuitStatus::Open, Some(now), Some(now + 30_000), true)
    } else {
        (status, None, None, false)
    };

    let mut command_tx=crate::writer::begin_repository_transaction(pool,"hot_read_circuit.record_violation").await?;
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS governed_surface, ($2)::text AS circuit_status, (0)::bigint AS consecutive_successes, ($3)::bigint AS consecutive_failures, ($4)::text AS last_violation_kind, ($5)::bigint AS last_opened_at_ms, ($6)::bigint AS retry_after_ms, (0)::bigint AS would_open, (1)::bigint AS total_requests, ($7)::bigint AS last_state_change_at_ms, ($8)::bigint AS first_observed_at_ms, ($9)::bigint AS updated_at_ms
), changed AS (
    UPDATE hot_read_circuit_states SET circuit_status = excluded.circuit_status, consecutive_successes = 0, consecutive_failures = excluded.consecutive_failures, last_violation_kind = excluded.last_violation_kind, last_opened_at_ms = COALESCE(excluded.last_opened_at_ms, hot_read_circuit_states.last_opened_at_ms), retry_after_ms = excluded.retry_after_ms, would_open = 0, total_requests = hot_read_circuit_states.total_requests + 1, last_state_change_at_ms = CASE WHEN excluded.circuit_status != hot_read_circuit_states.circuit_status THEN excluded.last_state_change_at_ms ELSE hot_read_circuit_states.last_state_change_at_ms END, first_observed_at_ms = COALESCE(hot_read_circuit_states.first_observed_at_ms, excluded.first_observed_at_ms), updated_at_ms = excluded.updated_at_ms
    FROM proposed excluded WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface) RETURNING 1
), added AS (
    INSERT INTO hot_read_circuit_states (governed_surface,circuit_status,consecutive_successes,consecutive_failures,last_violation_kind,last_opened_at_ms,retry_after_ms,would_open,total_requests,last_state_change_at_ms,first_observed_at_ms,updated_at_ms)
    SELECT excluded.governed_surface,excluded.circuit_status,excluded.consecutive_successes,excluded.consecutive_failures,excluded.last_violation_kind,excluded.last_opened_at_ms,excluded.retry_after_ms,excluded.would_open,excluded.total_requests,excluded.last_state_change_at_ms,excluded.first_observed_at_ms,excluded.updated_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM hot_read_circuit_states WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"
    )
    .bind(governed_surface)
    .bind(next_status.as_str())
    .bind(i64::from(next_failures))
    .bind(violation_kind)
    .bind(next_last_opened)
    .bind(next_retry_after)
    .bind(if circuit_opened { Some(now) } else { None::<i64> })
    .bind(now)
    .bind(now)
    .execute(&mut **command_tx)
    .await?;
    command_tx.commit().await?;
    Ok(())
}

pub async fn record_success(pool: &PgPool, governed_surface: &str) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let (status, successes, _, _, _, _) = get_circuit_state(pool, governed_surface).await?;

    let (new_status, new_successes) = match status {
        CircuitStatus::HalfOpen => {
            if successes + 1 >= 3 {
                (CircuitStatus::Closed, 0)
            } else {
                (CircuitStatus::HalfOpen, successes + 1)
            }
        }
        CircuitStatus::Closed => (CircuitStatus::Closed, successes + 1),
        CircuitStatus::Open => (CircuitStatus::HalfOpen, 1),
    };

    let state_changed = new_status != status;

    let mut command_tx=crate::writer::begin_repository_transaction(pool,"hot_read_circuit.record_success").await?;
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS governed_surface, ($2)::text AS circuit_status, ($3)::bigint AS consecutive_successes, (0)::bigint AS consecutive_failures, (NULL)::bigint AS retry_after_ms, (0)::bigint AS would_open, (1)::bigint AS total_requests, ($4)::bigint AS last_state_change_at_ms, ($5)::bigint AS first_observed_at_ms, ($6)::bigint AS updated_at_ms
), changed AS (
    UPDATE hot_read_circuit_states SET circuit_status = excluded.circuit_status, consecutive_successes = excluded.consecutive_successes, consecutive_failures = 0, retry_after_ms = NULL, would_open = 0, total_requests = hot_read_circuit_states.total_requests + 1, last_state_change_at_ms = CASE WHEN excluded.circuit_status != hot_read_circuit_states.circuit_status THEN excluded.last_state_change_at_ms ELSE hot_read_circuit_states.last_state_change_at_ms END, first_observed_at_ms = COALESCE(hot_read_circuit_states.first_observed_at_ms, excluded.first_observed_at_ms), updated_at_ms = excluded.updated_at_ms
    FROM proposed excluded WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface) RETURNING 1
), added AS (
    INSERT INTO hot_read_circuit_states (governed_surface,circuit_status,consecutive_successes,consecutive_failures,retry_after_ms,would_open,total_requests,last_state_change_at_ms,first_observed_at_ms,updated_at_ms)
    SELECT excluded.governed_surface,excluded.circuit_status,excluded.consecutive_successes,excluded.consecutive_failures,excluded.retry_after_ms,excluded.would_open,excluded.total_requests,excluded.last_state_change_at_ms,excluded.first_observed_at_ms,excluded.updated_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM hot_read_circuit_states WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"
    )
    .bind(governed_surface)
    .bind(new_status.as_str())
    .bind(i64::from(new_successes))
    .bind(if state_changed { Some(now) } else { None::<i64> })
    .bind(now)
    .bind(now)
    .execute(&mut **command_tx)
    .await?;
    command_tx.commit().await?;
    Ok(())
}

pub async fn record_would_open(
    pool: &PgPool,
    governed_surface: &str,
    violation_kind: &str,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let violation_kind = public_violation_kind(violation_kind);
    let (_status, _, failures, _, _, _) = get_circuit_state(pool, governed_surface).await?;

    let next_failures = failures + 1;
    let (next_would_open, would_open_increment) = if next_failures >= 3 {
        crate::metrics::increment_counter("hot_read_circuit_would_open_total");
        (1i64, 1i64)
    } else {
        (0, 0)
    };

    let mut command_tx=crate::writer::begin_repository_transaction(pool,"hot_read_circuit.record_would_open").await?;
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS governed_surface, ('closed')::text AS circuit_status, (0)::bigint AS consecutive_successes, ($2)::bigint AS consecutive_failures, ($3)::text AS last_violation_kind, ($4)::bigint AS would_open, (1)::bigint AS total_requests, ($5)::bigint AS total_would_open, ($6)::bigint AS first_observed_at_ms, ($7)::bigint AS updated_at_ms
), changed AS (
    UPDATE hot_read_circuit_states SET consecutive_successes = 0, consecutive_failures = excluded.consecutive_failures, last_violation_kind = excluded.last_violation_kind, would_open = excluded.would_open, total_requests = hot_read_circuit_states.total_requests + 1, total_would_open = hot_read_circuit_states.total_would_open + excluded.total_would_open, first_observed_at_ms = COALESCE(hot_read_circuit_states.first_observed_at_ms, excluded.first_observed_at_ms), updated_at_ms = excluded.updated_at_ms
    FROM proposed excluded WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface) RETURNING 1
), added AS (
    INSERT INTO hot_read_circuit_states (governed_surface,circuit_status,consecutive_successes,consecutive_failures,last_violation_kind,would_open,total_requests,total_would_open,first_observed_at_ms,updated_at_ms)
    SELECT excluded.governed_surface,excluded.circuit_status,excluded.consecutive_successes,excluded.consecutive_failures,excluded.last_violation_kind,excluded.would_open,excluded.total_requests,excluded.total_would_open,excluded.first_observed_at_ms,excluded.updated_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM hot_read_circuit_states WHERE (hot_read_circuit_states.governed_surface=excluded.governed_surface)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"
    )
    .bind(governed_surface)
    .bind(i64::from(next_failures))
    .bind(violation_kind)
    .bind(next_would_open)
    .bind(would_open_increment)
    .bind(now)
    .bind(now)
    .execute(&mut **command_tx)
    .await?;
    command_tx.commit().await?;
    Ok(())
}

pub fn public_violation_kind(raw: &str) -> &'static str {
    match raw {
        "timeout" | "hot_read_timeout" => "timeout",
        "busy" | "database_busy" | "postgresql_busy" => "busy",
        "unavailable" | "storage_unavailable" => "unavailable",
        "stale" | "storage_stale" => "stale",
        "projection_unavailable" => "projection_unavailable",
        "hot_read_circuit_open" => "hot_read_circuit_open",
        _ => {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("timeout") {
                "timeout"
            } else if lower.contains("busy") {
                "busy"
            } else if lower.contains("unavailable") {
                "unavailable"
            } else {
                "unavailable"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proposal_087_promotion_budget_tracks_total_requests_and_would_open() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let surface = "runs.list";

        // Initial state: no data
        let (total, would_open, last_change, first_observed) =
            get_promotion_budget(&pool, surface).await.unwrap();
        assert_eq!(total, 0);
        assert_eq!(would_open, 0);
        assert!(last_change.is_none());
        assert!(first_observed.is_none());

        // Record some successes; first_observed_at_ms should be set on first insert
        record_success(&pool, surface).await.unwrap();
        record_success(&pool, surface).await.unwrap();
        let (total, would_open, _, first_observed) =
            get_promotion_budget(&pool, surface).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(would_open, 0);
        assert!(
            first_observed.is_some(),
            "first_observed_at_ms must be set after first record_success"
        );

        // Record would_open violations (observe mode)
        record_would_open(&pool, surface, "timeout").await.unwrap();
        record_would_open(&pool, surface, "timeout").await.unwrap();
        record_would_open(&pool, surface, "timeout").await.unwrap();
        let (total, would_open_count, _, _) = get_promotion_budget(&pool, surface).await.unwrap();
        // 3 would_open violations should have set would_open on the 3rd
        assert!(
            total >= 5,
            "total_requests should include would_open events: {total}"
        );
        assert_eq!(
            would_open_count, 1,
            "third would_open should increment counter"
        );
    }

    #[tokio::test]
    async fn proposal_087_hot_read_violation_kind_never_persists_raw_error_text() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let raw = "timeout opening /Users/user/private/control-plane.db with token sk-secret";

        record_violation(&pool, "storage.health", raw)
            .await
            .unwrap();

        let stored: String = pg_test_support::scalar!(
            &pool,
            "SELECT last_violation_kind FROM hot_read_circuit_states WHERE governed_surface = 'storage.health'",
        );
        assert_eq!(stored, "timeout");
        assert!(!stored.contains("/Users/user"));
        assert!(!stored.contains("sk-secret"));
    }
}
