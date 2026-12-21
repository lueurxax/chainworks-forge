//! Operator restore is a durable global lifecycle window, never a target wipe.
use super::*;
use serde::{Deserialize, Serialize};

pub(crate) const RESTORE_MARKER: &str = "restore_in_progress";
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RestoreFence {
    pub restore_id: String,
    pub backup_id: String,
    pub manifest_hash: String,
    pub frontier: i64,
    pub destination: PathBuf,
    pub deadline_ms: i64,
}

/// Compatibility/internal helper. Operator boundaries should require the CAS
/// variant so the displayed last-good point cannot change before execution.
pub async fn restore_last_verified(pool: &PgPool) -> Result<Vec<(String, i64)>> {
    let id: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("verified_backup_missing"))?;
    restore_last_verified_expected(pool, &id).await
}

pub async fn restore_last_verified_expected(
    pool: &PgPool,
    expected_backup_id: &str,
) -> Result<Vec<(String, i64)>> {
    let deadline = now() + 120_000;
    let result = tokio::time::timeout(Duration::from_secs(120), async {
        // Passive host observations must not change the execution image
        // between its two exact comparisons. Never postpone a disruptive
        // interruption, a policy change or a real scheduler mutation.
        let _passive = match crate::session_store::get(pool) {
            Some(store) => Some(crate::session_store::authority::native::network::serialize(&store).await),
            None => None,
        };
        let _management = cleanup::lifecycle_lock(pool, "management").await?;
        let fence = begin_restore(pool, expected_backup_id, deadline).await?;
        let result = async {
            verify_owned_backup(pool, &fence.destination).await?;
            recovery::ensure_supported_disk(&fence.destination)?;
            let manifest_path = fence.destination.join("manifest.json");
            // Reject redirected sources before reading any committed bytes.
            ensure!(
                !tokio::fs::symlink_metadata(&manifest_path)
                    .await?
                    .file_type()
                    .is_symlink(),
                "invalid_backup_destination"
            );
            let bytes = tokio::fs::read(manifest_path).await?;
            ensure!(
                crate::evidence_spool::sha256_hex(&bytes) == fence.manifest_hash,
                StorageError::Integrity
            );
            let manifest: serde_json::Value = serde_json::from_slice(&bytes)?;
            ensure!(
                manifest["backup_id"].as_str() == Some(fence.backup_id.as_str()),
                StorageError::Integrity
            );
            let archive_root = owned_root(pool, "archives").await?;
            let owner = recovery::archive::owner(pool).await?;
            let archives = recovery::archive::pointers(&owner).await?;
            for (event, path, hash) in archives {
                ensure!(
                    Path::new(&path) == archive_root.join(format!("accepted-{event}-{hash}.json")),
                    "invalid_archive_source"
                );
                if let Ok(metadata) = tokio::fs::symlink_metadata(&path).await {
                    ensure!(
                        metadata.is_file() && !metadata.file_type().is_symlink(),
                        "invalid_archive_source"
                    );
                }
            }
            let target = super::super::backend_for(pool)
                .await?
                .ok_or(StorageError::Unavailable)?;
            recovery::restore_postgresql_fenced(pool, &fence.destination, &target, &fence).await
        }
        .await;
        if let Err(error)=&result {
            // Fixed categories only. No driver detail, paths or source material.
            let reason = match error.root_cause().to_string().as_str() {
                "publication_authority_mismatch" => "publication_authority_mismatch",
                "session_restore_binding_mismatch" => "session_restore_binding_mismatch",
                "session_restore_rows_mismatch" => "session_restore_rows_mismatch",
                "invalid_monitor_witness" => "invalid_monitor_witness",
                "unexpected_monitor_transition" => "unexpected_monitor_transition",
                "restore_frontier_diverged" => "restore_frontier_diverged",
                "publication_draft_bytes_missing" => "publication_draft_bytes_missing",
                "archive_acceptance_mismatch" => "archive_acceptance_mismatch",
                "archive_candidate_missing" => "archive_candidate_missing",
                "archive_busy" => "archive_busy",
                "archive_head_changed" => "archive_head_changed",
                "unexpected_restore_controller" => "unexpected_restore_controller",
                "source_epoch_mismatch" => "source_epoch_mismatch",
                "missing_source_epoch" => "missing_source_epoch",
                "missing_repair_guard" => "missing_repair_guard",
                "accepted_history_changed" => "accepted_history_changed",
                "publication_history_gap" => "publication_history_gap",
                "clock_prefix_changed" => "clock_prefix_changed",
                "missing_execution_policy" => "missing_execution_policy",
                "unexpected_backup_metadata" => "unexpected_backup_metadata",
                "missing_frozen_backup" => "missing_frozen_backup",
                "restore_basis_changed" => "restore_basis_changed",
                "unexpected_restore_window" => "unexpected_restore_window",
                "cold_authority_reconciliation_required" => "cold_authority_reconciliation_required",
                "invalid_restart_identity" => "invalid_restart_identity",
                "invalid_restart_reaper" => "invalid_restart_reaper",
                "restart_observation_out_of_range" => "restart_observation_out_of_range",
                "unexpected_runtime_invalidation" => "unexpected_runtime_invalidation",
                "changed_runtime_invalidation" => "changed_runtime_invalidation",
                "invalid_runtime_health_time" => "invalid_runtime_health_time",
                "invalid_runtime_health_projection" => "invalid_runtime_health_projection",
                "publication_outcome_unknown" => "publication_outcome_unknown",
                _ if error.is::<sqlx::Error>() => "restore_database_error",
                _ => "restore_failed",
            };
            tracing::warn!(reason,"Operator restore rejected");
            recovery::fail_backup(pool, &fence.restore_id, "restore_failed").await?;
        }
        result
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            // The operator future may be cancelled during external I/O. The
            // startup/periodic reconciler also performs this original-deadline
            // expiry; held routes remain fail-closed until a successful retry.
            expire_restores(pool).await?;
            anyhow::bail!("operating_budget_exceeded")
        }
    }
}

pub(crate) async fn drain_readers(pool: &PgPool, deadline: i64) -> Result<crate::writer::QueuedTransaction> {
    // Take the restore fence at a cut with no transient readers. A release
    // would otherwise change the owner frontier after namespace validation.
    // Yield the writer between attempts so current readers can finish.
    loop {
        ensure!(deadline > now(), "operating_budget_exceeded");
        let mut tx = begin_repository_transaction(pool, "review_storage.backup_begin").await?;
        crate::repos::review_source_access::require_source_production(&mut tx).await?;
        cleanup::expire_readers(&mut tx).await?;
        let active: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_reader_pins)")
                .fetch_one(&mut **tx)
                .await?;
        if !active {
            return Ok(tx);
        }
        tx.rollback().await?;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) async fn begin_restore(
    pool: &PgPool,
    expected: &str,
    deadline: i64,
) -> Result<RestoreFence> {
    let mut tx = drain_readers(pool,deadline).await?;
    let (id,hash,destination):(String,String,String)=sqlx::query_as("SELECT v.backup_id,v.manifest_hash,w.destination FROM review_storage_last_verified_backup v JOIN review_storage_backup_windows w USING(backup_id) WHERE v.singleton=1 AND w.state='verified'").fetch_optional(&mut **tx).await?.ok_or_else(||anyhow::anyhow!("verified_backup_missing"))?;
    ensure!(id == expected, "verified_backup_changed");
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')) OR EXISTS(SELECT 1 FROM review_storage_routes WHERE state='freezing') OR EXISTS(SELECT 1 FROM review_storage_cleanup WHERE state='deleting')").fetch_one(&mut **tx).await?;
    ensure!(!busy, "review_storage_lifecycle_busy");
    ensure!(deadline > now(), "operating_budget_exceeded");
    let frontier: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(event_id),0) FROM review_storage_acceptances")
            .fetch_one(&mut **tx)
            .await?;
    let fence = RestoreFence {
        restore_id: uuid::Uuid::new_v4().to_string(),
        backup_id: id,
        manifest_hash: hash,
        frontier,
        destination: PathBuf::from(destination),
        deadline_ms: deadline,
    };
    sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination,manifest_json,error_code) VALUES($1,'backup_freezing',$2,$3,$4,$5,$6,$7)").bind(&fence.restore_id).bind(now()).bind(deadline).bind(frontier).bind(fence.destination.to_string_lossy().as_ref()).bind(serde_json::to_string(&fence)?).bind(RESTORE_MARKER).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO review_storage_restore_basis(restore_id,run_id,held_epoch,generation,policy_version) SELECT $1,r.run_id,r.epoch+CASE WHEN r.state='active' THEN 1 ELSE 0 END,COALESCE((SELECT MAX(generation) FROM review_storage_acceptances a WHERE a.run_id=r.run_id),0),COALESCE((SELECT version FROM review_source_access_policies p WHERE p.run_id=r.run_id),0) FROM review_storage_routes r WHERE r.backend='postgresql_v1'").bind(&fence.restore_id).execute(&mut **tx).await?;
    sqlx::query("UPDATE review_storage_routes SET state='held',epoch=epoch+1 WHERE backend='postgresql_v1' AND state='active'").execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(fence)
}

/// Called inside the final native writer transaction before route publication.
pub(crate) async fn validate_restore_tx(
    conn: &mut sqlx::PgConnection,
    fence: &RestoreFence,
) -> Result<()> {
    crate::repos::review_source_access::require_source_production(conn).await?;
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows w JOIN review_storage_last_verified_backup v ON v.singleton=1 WHERE w.backup_id=$1 AND w.state IN ('backup_freezing','capturing','verifying') AND w.error_code='restore_in_progress' AND w.deadline_ms>$2 AND w.frontier=$3 AND v.backup_id=$4 AND v.manifest_hash=$5 AND NOT EXISTS(SELECT 1 FROM review_storage_acceptances a JOIN review_storage_routes r ON r.run_id=a.run_id WHERE r.backend='postgresql_v1' AND a.event_id>$3))").bind(&fence.restore_id).bind(now()).bind(fence.frontier).bind(&fence.backup_id).bind(&fence.manifest_hash).fetch_one(&mut *conn).await?;
    ensure!(valid, "restore_basis_changed");
    let changed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_restore_basis b LEFT JOIN review_storage_routes r ON r.run_id=b.run_id WHERE b.restore_id=$1 AND (r.run_id IS NULL OR r.backend<>'postgresql_v1' OR r.state<>'held' OR r.epoch<>b.held_epoch OR COALESCE((SELECT MAX(generation) FROM review_storage_acceptances a WHERE a.run_id=b.run_id),0)<>b.generation OR COALESCE((SELECT version FROM review_source_access_policies p WHERE p.run_id=b.run_id),0)<>b.policy_version)) OR EXISTS(SELECT 1 FROM review_storage_routes r WHERE r.backend='postgresql_v1' AND NOT EXISTS(SELECT 1 FROM review_storage_restore_basis b WHERE b.restore_id=$1 AND b.run_id=r.run_id))").bind(&fence.restore_id).fetch_one(&mut *conn).await?;
    ensure!(!changed, "restore_basis_changed");
    Ok(())
}

async fn expire_restores(pool: &PgPool) -> Result<()> {
    // An absence skips only this idle turn. Any potentially expirable restore
    // still takes writer ownership and samples its deadline against now below.
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows
         WHERE state IN ('backup_freezing','capturing','verifying') AND error_code='restore_in_progress')",
    )
    .fetch_one(pool)
    .await?;
    if !pending {
        return Ok(());
    }
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='failed',error_code='operating_budget_exceeded' WHERE state IN ('backup_freezing','capturing','verifying') AND error_code='restore_in_progress' AND deadline_ms<=$1").bind(now()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}

/// A live owner holds management flock. An unlocked pending restore survived a
/// process/task interruption, so cancel it without exposing any held generation.
pub(crate) async fn reconcile_restore(pool: &PgPool) -> Result<()> {
    expire_restores(pool).await?;
    let pending:Option<String>=sqlx::query_scalar("SELECT backup_id FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying') AND error_code='restore_in_progress'").fetch_optional(pool).await?;
    if let Some(id) = pending {
        match cleanup::lifecycle_lock(pool, "management").await {
            Ok(_ownership) => recovery::fail_backup(pool, &id, "restore_interrupted").await?,
            Err(error) if error.to_string() == "review_storage_lifecycle_busy" => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
