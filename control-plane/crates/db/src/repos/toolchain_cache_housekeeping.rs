// P066 T18: toolchain_cache_housekeeping_readbacks repo.
//
// Low-churn projection: one row per housekeeping sweep.
// Used as promotion gate evidence for Phase 3 catalog backfill.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

#[derive(Clone, Debug, PartialEq)]
pub struct ToolchainCacheHousekeepingReadback {
    pub id: String,
    pub last_sweep_started_at: DateTime<Utc>,
    pub run_scoped_roots_pruned: i64,
    pub run_scoped_prune_failures: i64,
    pub oldest_eligible_root_age_days: Option<f64>,
    pub disk_pressure_blocks: i64,
    pub quarantined_roots_created: i64,
    pub created_at: DateTime<Utc>,
}

pub async fn insert(
    pool: &SqlitePool,
    readback: &ToolchainCacheHousekeepingReadback,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "toolchain_cache_housekeeping.insert",
        insert_toolchain_cache_housekeeping_readback_query(readback)
    )
    .context("insert toolchain_cache_housekeeping_readback")?;
    Ok(())
}

pub async fn latest(pool: &SqlitePool) -> Result<Option<ToolchainCacheHousekeepingReadback>> {
    let row = sqlx::query(
        r#"SELECT id, last_sweep_started_at, run_scoped_roots_pruned,
                  run_scoped_prune_failures, oldest_eligible_root_age_days,
                  disk_pressure_blocks, quarantined_roots_created, created_at
           FROM toolchain_cache_housekeeping_readbacks
           ORDER BY last_sweep_started_at DESC, id ASC
           LIMIT 1"#,
    )
    .fetch_optional(pool)
    .await
    .context("load latest toolchain_cache_housekeeping_readback")?;

    row.map(parse_row).transpose()
}

fn parse_datetime(raw: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(raw)
        .with_context(|| format!("parse datetime: {raw}"))?
        .with_timezone(&Utc))
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/toolchain_cache_housekeeping.rs"
));

#[cfg(test)]
mod record_adapter_tests {
    use super::*;

    #[tokio::test]
    async fn malformed_timestamp_keeps_raw_retry_classification_context() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        let valid = "2026-01-02T03:04:05Z";
        for raw in ["busy", "locked"] {
            for (started, created) in [(raw, valid), (valid, raw)] {
                let row = sqlx::query(
                    "SELECT 'fixture' AS id, ? AS last_sweep_started_at,
                    0 AS run_scoped_roots_pruned, 0 AS run_scoped_prune_failures,
                    0.0 AS oldest_eligible_root_age_days, 0 AS disk_pressure_blocks,
                    0 AS quarantined_roots_created, ? AS created_at",
                )
                .bind(started)
                .bind(created)
                .fetch_one(&pool)
                .await
                .unwrap();
                let error = parse_row(row).unwrap_err();
                assert!(error.downcast_ref::<chrono::ParseError>().is_some());
                assert!(crate::p046_retry::is_transient_db_error(&error));
                assert!(
                    error.chain().any(|source| source.to_string().contains(raw)),
                    "{error:#}"
                );
            }
        }
        pool.close().await;
    }
}
