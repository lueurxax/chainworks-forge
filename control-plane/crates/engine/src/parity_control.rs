//! P041 Cargo selectors for the canonical gate owner.

#[path = "../tests/support/parity_control_bridge.rs"]
mod bridge;
pub use bridge::*;

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::tempdir;
    #[test]
    fn lease_record_roundtrip_preserves_all_fields() -> Result<()> {
        run_control_test("lease_record_roundtrip_preserves_all_fields")
    }

    #[test]
    fn metadata_never_index_is_created_on_init() -> Result<()> {
        run_control_test("metadata_never_index_is_created_on_init")
    }

    #[test]
    fn reclaim_marker_blocked_manual_recovery_roundtrip() -> Result<()> {
        run_control_test("reclaim_marker_blocked_manual_recovery_roundtrip")
    }

    #[test]
    fn atomic_write_leaves_no_temp_file_on_success() -> Result<()> {
        run_control_test("atomic_write_leaves_no_temp_file_on_success")
    }

    #[test]
    fn reclaim_decision_covers_all_four_cases() -> Result<()> {
        run_control_test("reclaim_decision_covers_all_four_cases")
    }

    #[test]
    fn stale_owner_detection_requires_two_stale_observations() -> Result<()> {
        run_control_test("stale_owner_detection_requires_two_stale_observations")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn get_process_birth_unix_ms_returns_nonzero_for_self() -> Result<()> {
        run_control_test("get_process_birth_unix_ms_returns_nonzero_for_self")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn get_process_birth_unix_ms_returns_none_for_missing_pid() -> Result<()> {
        run_control_test("get_process_birth_unix_ms_returns_none_for_missing_pid")
    }

    #[test]
    fn write_pre_cleanup_publication_emits_full_required_fields() -> Result<()> {
        run_control_test("write_pre_cleanup_publication_emits_full_required_fields")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_owner_identity_stays_stable_after_five_seconds() -> Result<()> {
        run_control_test("native_owner_identity_stays_stable_after_five_seconds")
    }

    #[tokio::test]
    async fn wal_checkpoint_before_readback_succeeds_on_wal_db() -> Result<()> {
        let dir = tempdir()?;
        let db_path = dir.path().join("wal_ckpt_test.sqlite");
        let db_url = format!("sqlite://{}", db_path.to_string_lossy());
        let pool = db::pool::create_pool(&db_url).await?;
        // Write a row so the WAL has at least one frame
        sqlx::query("CREATE TABLE IF NOT EXISTS _wal_ckpt_sentinel (v INTEGER)")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO _wal_ckpt_sentinel VALUES (1)")
            .execute(&pool)
            .await?;
        // Checkpoint must succeed with an open write pool
        wal_checkpoint_before_readback(&pool).await?;
        Ok(())
    }
}
