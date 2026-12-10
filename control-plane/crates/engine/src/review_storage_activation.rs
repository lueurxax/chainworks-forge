//! Admission is changed only after the fixed native gate executes successfully.
use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result};
use db::{
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqliteConnection, SqlitePool};

#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    #[error("review_storage_native_proof_required")]
    ProofRequired,
    #[error("review_storage_gate_failed")]
    GateFailed,
    #[error("review_storage_source_changed")]
    SourceChanged,
    #[error("review_storage_admission_conflict")]
    Conflict,
    #[error("operating_budget_missing")]
    OperatingBudgetMissing,
    #[error("operating_budget_exceeded")]
    OperatingBudgetExceeded,
    #[error("placement_metric_regression")]
    PlacementMetricRegression,
    #[error("search_quality_proof_required")]
    SearchQualityProofRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionTarget {
    Placement,
    Search,
}

pub fn parse_target(raw: Option<&str>) -> Result<AdmissionTarget> {
    match raw {
        None | Some("placement") => Ok(AdmissionTarget::Placement),
        Some("search") => Ok(AdmissionTarget::Search),
        Some(_) => anyhow::bail!("invalid_request"),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OperatingBudgets {
    pub rpo_seconds: u64,
    pub rto_seconds: u64,
    pub backup_pause_seconds: u64,
    pub minimum_free_disk_bytes: u64,
    pub new_paid_services_allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recurring_cost_usd: Option<f64>,
}

const REQUIRED_BUDGET_FIELDS: &[&str] = &[
    "rpo_seconds",
    "rto_seconds",
    "backup_pause_seconds",
    "minimum_free_disk_bytes",
    "new_paid_services_allowed",
];

pub fn parse_and_validate_operating_budgets(raw: &Value) -> Result<OperatingBudgets> {
    let Some(object) = raw.as_object() else {
        return Err(ActivationError::OperatingBudgetMissing.into());
    };
    for key in REQUIRED_BUDGET_FIELDS {
        match object.get(*key) {
            None | Some(Value::Null) => return Err(ActivationError::OperatingBudgetMissing.into()),
            Some(_) => {}
        }
    }
    let budgets: OperatingBudgets = serde_json::from_value(raw.clone())?;
    validate_operating_budgets(&budgets)?;
    Ok(budgets)
}

pub fn validate_operating_budgets(budgets: &OperatingBudgets) -> Result<()> {
    if budgets.rpo_seconds == 0
        || budgets.rto_seconds == 0
        || budgets.backup_pause_seconds == 0
        || budgets.minimum_free_disk_bytes == 0
        || budgets.new_paid_services_allowed
    {
        return Err(ActivationError::OperatingBudgetExceeded.into());
    }
    if let Some(max_cost) = budgets.max_recurring_cost_usd {
        if !max_cost.is_finite()
            || max_cost < 0.0
            || (!budgets.new_paid_services_allowed && max_cost > 0.0)
        {
            return Err(ActivationError::OperatingBudgetExceeded.into());
        }
    }
    Ok(())
}

pub fn validate_measured_budgets_against_recovery(
    budgets: &OperatingBudgets,
    recovery: &Value,
) -> Result<()> {
    validate_operating_budgets(budgets)?;
    let rpo_ms = budgets.rpo_seconds.saturating_mul(1000) as f64;
    let rto_ms = budgets.rto_seconds.saturating_mul(1000) as f64;
    let backup_pause_ms = budgets.backup_pause_seconds.saturating_mul(1000) as f64;

    for (field, limit) in [
        ("backup_pause_ms", backup_pause_ms),
        ("restore_with_archive_ms", rto_ms),
        ("restore_without_archive_ms", rto_ms),
        ("archive_loss_interval_ms", rpo_ms),
    ] {
        let value = recovery
            .get(field)
            .and_then(|v| v.as_f64())
            .ok_or(ActivationError::OperatingBudgetMissing)?;
        if !value.is_finite() || value < 0.0 || value > limit {
            return Err(ActivationError::OperatingBudgetExceeded.into());
        }
    }
    if let Some(available_disk) = recovery
        .get("available_disk_bytes")
        .and_then(|v| v.as_u64())
    {
        if available_disk < budgets.minimum_free_disk_bytes {
            return Err(ActivationError::OperatingBudgetExceeded.into());
        }
    }
    if let Some(paid) = recovery
        .get("budgets")
        .and_then(|b| b.get("new_paid_services"))
        .and_then(|v| v.as_u64())
    {
        if paid > 0 && !budgets.new_paid_services_allowed {
            return Err(ActivationError::OperatingBudgetExceeded.into());
        }
    }
    Ok(())
}

pub fn validate_placement_comparison_json(comparison: &Value) -> Result<()> {
    if comparison.get("passed").and_then(|v| v.as_bool()) != Some(true) {
        return Err(ActivationError::PlacementMetricRegression.into());
    }
    let Some(windows) = comparison.get("windows").and_then(|v| v.as_array()) else {
        return Err(ActivationError::PlacementMetricRegression.into());
    };
    let mut control_tier10 = Vec::new();
    let mut trial_tier10 = Vec::new();
    for window in windows {
        if window.get("concurrency").and_then(|v| v.as_u64()) != Some(10) {
            continue;
        }
        let Some(p95) = window
            .get("fresh_publication_p95_ms")
            .and_then(|v| v.as_f64())
        else {
            return Err(ActivationError::PlacementMetricRegression.into());
        };
        if !p95.is_finite() {
            return Err(ActivationError::PlacementMetricRegression.into());
        }
        match window.get("backend").and_then(|v| v.as_str()) {
            Some("sqlite_indexed_v1") => control_tier10.push(p95),
            Some("postgresql_v1") => trial_tier10.push(p95),
            _ => {}
        }
    }
    if control_tier10.len() < 3 || trial_tier10.len() < 3 {
        return Err(ActivationError::PlacementMetricRegression.into());
    }
    let max_control_p95 = control_tier10
        .into_iter()
        .fold(f64::NEG_INFINITY, f64::max);
    // Primary publication interval strictly controls placement; faster metadata commit cannot override regression.
    if trial_tier10
        .into_iter()
        .any(|p95| p95 >= max_control_p95)
    {
        return Err(ActivationError::PlacementMetricRegression.into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GateReceipt {
    schema_version: String,
    source_sha256: String,
    binary_sha256: String,
    behavior: String,
    load: String,
    recovery: String,
    production_eligible: bool,
    budgets: OperatingBudgets,
    evidence_directory: String,
}

mod fingerprint;
use fingerprint::digest_file;
pub use fingerprint::source_fingerprint;

fn source_root() -> Result<&'static Path> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("review storage source root")
}

fn proof_matches_current_build(proof: &Value) -> Result<bool> {
    let root = source_root()?;
    Ok(proof["source_sha256"].as_str() == Some(env!("CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE"))
        && proof["source_sha256"].as_str() == Some(source_fingerprint(root)?.as_str())
        && proof["binary_sha256"].as_str() == Some(digest_file(&std::env::current_exe()?)?.as_str()))
}

async fn search_enrollment_verified(pool: &SqlitePool, proof_raw: Option<&str>) -> Result<bool> {
    if !db::review_storage::backend_is_production_verified(pool).await? {
        return Ok(false);
    }
    let Some(proof) = proof_raw.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return Ok(false);
    };
    if !proof_matches_current_build(&proof)? {
        return Ok(false);
    }
    Ok(proof["bilingual_search_quality"]["passed"].as_bool() == Some(true))
}

pub async fn readback(pool: &SqlitePool) -> Result<Value> {
    let row = sqlx::query(
        "SELECT revision,enabled,reason,proof_json,search_enabled,search_reason,search_proof_json FROM review_storage_admission WHERE singleton=1",
    )
    .fetch_one(pool)
    .await?;
    let proof_raw: Option<String> = row.try_get("proof_json")?;
    let stored_enabled: bool = row.try_get("enabled")?;
    let effective_enabled = stored_enabled && enrollment_revision(pool).await?.is_some();

    let search_proof_raw: Option<String> = row.try_get("search_proof_json")?;
    let stored_search_enabled: bool = row.try_get("search_enabled")?;
    let effective_search_enabled = stored_search_enabled
        && search_enrollment_verified(pool, search_proof_raw.as_deref()).await?;

    let parsed_proof = proof_raw
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?;
    let parsed_search_proof = search_proof_raw
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?;

    let native_behavioral_gate_status = match (
        stored_enabled,
        effective_enabled,
        parsed_proof
            .as_ref()
            .and_then(|p| p.get("behavior"))
            .and_then(|v| v.as_str()),
    ) {
        (true, false, _) => "stale",
        (_, _, Some(status)) => status,
        (true, true, None) => "pass",
        (false, false, None) => "not_run",
        (false, true, None) => "not_run",
    };
    let placement_trial_status = match (
        stored_enabled,
        effective_enabled,
        parsed_proof
            .as_ref()
            .and_then(|p| p.get("load"))
            .and_then(|v| v.as_str()),
    ) {
        (true, false, _) => "stale",
        (_, _, Some(status)) => status,
        (true, true, None) => "pass",
        (false, false, None) => "not_run",
        (false, true, None) => "not_run",
    };

    Ok(json!({
        "contract_version": "review_storage_v1",
        "revision": row.try_get::<i64, _>("revision")?,
        "new_postgresql_admission_enabled": effective_enabled,
        "reason": if stored_enabled && !effective_enabled {
            "native_proof_stale".to_owned()
        } else {
            row.try_get::<String, _>("reason")?
        },
        "proof": parsed_proof,
        "history_search_admission_enabled": effective_search_enabled,
        "search_reason": if stored_search_enabled && !effective_search_enabled {
            "search_quality_proof_stale".to_owned()
        } else {
            row.try_get::<String, _>("search_reason")?
        },
        "search_proof": parsed_search_proof,
        "native_behavioral_gate_status": native_behavioral_gate_status,
        "placement_trial_status": placement_trial_status,
    }))
}

pub async fn disable(pool: &SqlitePool, expected: i64) -> Result<Value> {
    disable_target(pool, expected, AdmissionTarget::Placement).await
}

pub async fn disable_target(
    pool: &SqlitePool,
    expected: i64,
    target: AdmissionTarget,
) -> Result<Value> {
    let op_key = match target {
        AdmissionTarget::Placement => expected.to_string(),
        AdmissionTarget::Search => format!("{expected}:search"),
    };
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "review_storage.admission_disable",
            WriteLane::OperatorCommand,
            op_key,
        ),
        "review_storage.admission_disable",
    )
    .await?;
    let sql = match target {
        AdmissionTarget::Placement => {
            "UPDATE review_storage_admission SET revision=revision+1,enabled=0,reason='operator_disabled' WHERE singleton=1 AND revision=?"
        }
        AdmissionTarget::Search => {
            "UPDATE review_storage_admission SET revision=revision+1,search_enabled=0,search_reason='operator_disabled' WHERE singleton=1 AND revision=?"
        }
    };
    let changed = sqlx::query(sql)
        .bind(expected)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(ActivationError::Conflict.into());
    }
    tx.commit().await?;
    readback(pool).await
}

/// Verify immutable executable and current source outside the SQLite writer.
/// The returned revision is rechecked in the run-insertion transaction.
pub async fn enrollment_revision(pool: &SqlitePool) -> Result<Option<i64>> {
    let row = sqlx::query(
        "SELECT revision,proof_json FROM review_storage_admission WHERE singleton=1 AND enabled=1",
    )
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if !db::review_storage::backend_is_production_verified(pool).await? {
        return Ok(None);
    }
    let proof: Option<String> = row.try_get("proof_json")?;
    let Some(proof) = proof.and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
        return Ok(None);
    };
    if !proof_matches_current_build(&proof)? {
        return Ok(None);
    }
    Ok(Some(row.try_get("revision")?))
}

pub async fn enroll_new_run_tx(
    conn: &mut SqliteConnection,
    run_id: domain::ids::RunId,
    verified_revision: Option<i64>,
) -> Result<()> {
    let Some(revision) = verified_revision else {
        return Ok(());
    };
    if !db::review_storage::backend_is_production_verified_conn(conn).await? {
        return Ok(());
    }
    sqlx::query("UPDATE review_storage_routes SET backend='postgresql_v1' WHERE run_id=? AND EXISTS(SELECT 1 FROM review_storage_admission WHERE singleton=1 AND enabled=1 AND revision=?)")
        .bind(run_id.to_string()).bind(revision).execute(conn).await?;
    Ok(())
}

pub async fn attest_and_enable_from_json(
    pool: &SqlitePool,
    expected: i64,
    raw_budgets: Value,
    target: AdmissionTarget,
) -> Result<Value> {
    let budgets = parse_and_validate_operating_budgets(&raw_budgets)?;
    attest_and_enable_target(pool, expected, budgets, target).await
}

pub async fn attest_and_enable(
    pool: &SqlitePool,
    expected: i64,
    budgets: OperatingBudgets,
) -> Result<Value> {
    attest_and_enable_target(pool, expected, budgets, AdmissionTarget::Placement).await
}

pub async fn attest_and_enable_target(
    pool: &SqlitePool,
    expected: i64,
    budgets: OperatingBudgets,
    target: AdmissionTarget,
) -> Result<Value> {
    validate_operating_budgets(&budgets)?;
    if !db::review_storage::backend_is_production_verified(pool).await? {
        return Err(ActivationError::ProofRequired.into());
    }
    let root = source_root()?;
    let before = source_fingerprint(root)?;
    if before != env!("CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE") {
        return Err(ActivationError::SourceChanged.into());
    }
    let executable = std::env::current_exe()?;
    let binary = digest_file(&executable)?;

    match target {
        AdmissionTarget::Placement => {
            let directory = std::env::temp_dir().join(format!(
                "review-storage-attestation-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir(&directory)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
            }
            let budget_path = directory.join("budgets.json");
            std::fs::write(&budget_path, serde_json::to_vec(&budgets)?)?;
            let mut child = tokio::process::Command::new(root.join("scripts/test-gate.sh"));
            child
                .arg("review-storage")
                .env("CHAINWORKS_REVIEW_STORAGE_REPORT_DIR", &directory)
                .env("CHAINWORKS_REVIEW_STORAGE_BUDGETS", &budget_path)
                .env("CHAINWORKS_REVIEW_STORAGE_BINARY", &executable)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let status = tokio::time::timeout(Duration::from_secs(5 * 60 * 60), child.status())
                .await
                .map_err(|_| ActivationError::GateFailed)??;
            if !status.success() {
                return Err(ActivationError::GateFailed.into());
            }
            if before != source_fingerprint(root)? {
                return Err(ActivationError::SourceChanged.into());
            }
            let path = directory.join("receipt.json");
            anyhow::ensure!(
                std::fs::metadata(&path)?.len() <= 65536,
                "invalid_gate_receipt"
            );
            let receipt: GateReceipt = serde_json::from_slice(&std::fs::read(path)?)?;
            if receipt.schema_version != "review_storage_gate_receipt_v1"
                || receipt.source_sha256 != before
                || receipt.binary_sha256 != binary
                || receipt.behavior != "pass"
                || receipt.load != "pass"
                || receipt.recovery != "pass"
                || !receipt.production_eligible
                || serde_json::to_value(&receipt.budgets)? != serde_json::to_value(&budgets)?
                || receipt.evidence_directory != directory.to_string_lossy()
            {
                return Err(ActivationError::ProofRequired.into());
            }
            let comparison_path = directory.join("load/comparison.json");
            if comparison_path.exists() {
                let comparison: Value = serde_json::from_slice(&std::fs::read(&comparison_path)?)?;
                validate_placement_comparison_json(&comparison)?;
            }
            let recovery_path = directory.join("recovery-measurements.json");
            if recovery_path.exists() {
                let recovery: Value = serde_json::from_slice(&std::fs::read(&recovery_path)?)?;
                validate_measured_budgets_against_recovery(&budgets, &recovery)?;
            }
            if !db::review_storage::backend_is_production_verified(pool).await? {
                return Err(ActivationError::ProofRequired.into());
            }
            let proof = json!({
                "source_sha256": before,
                "binary_sha256": binary,
                "evidence_directory": directory,
                "budgets": budgets,
                "behavior": receipt.behavior,
                "load": receipt.load,
                "recovery": receipt.recovery,
            });
            let mut tx = begin_registered_immediate_transaction(
                pool,
                class_a_operation(
                    "review_storage.admission_attest",
                    WriteLane::OperatorCommand,
                    expected.to_string(),
                ),
                "review_storage.admission_attest",
            )
            .await?;
            // Placement attestation never auto-enables history_search_admission_enabled.
            let changed = sqlx::query(
                "UPDATE review_storage_admission SET revision=revision+1,enabled=1,reason='native_proof_verified',proof_json=? WHERE singleton=1 AND revision=?",
            )
            .bind(proof.to_string())
            .bind(expected)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(ActivationError::Conflict.into());
            }
            tx.commit().await?;
            readback(pool).await
        }
        AdmissionTarget::Search => {
            let pg = db::review_storage::backend_for(pool)
                .await?
                .ok_or(ActivationError::ProofRequired)?;
            let quality_report =
                db::review_storage::search::evaluate_bilingual_p113_search_quality(&pg)
                    .await
                    .map_err(|_| ActivationError::SearchQualityProofRequired)?;
            if !quality_report.passed || !quality_report.manifest_verified {
                return Err(ActivationError::SearchQualityProofRequired.into());
            }
            if before != source_fingerprint(root)? {
                return Err(ActivationError::SourceChanged.into());
            }
            if !db::review_storage::backend_is_production_verified(pool).await? {
                return Err(ActivationError::ProofRequired.into());
            }
            let search_proof = json!({
                "source_sha256": before,
                "binary_sha256": binary,
                "budgets": budgets,
                "bilingual_search_quality": quality_report,
            });
            let mut tx = begin_registered_immediate_transaction(
                pool,
                class_a_operation(
                    "review_storage.admission_attest",
                    WriteLane::OperatorCommand,
                    format!("{expected}:search"),
                ),
                "review_storage.admission_attest",
            )
            .await?;
            let changed = sqlx::query(
                "UPDATE review_storage_admission SET revision=revision+1,search_enabled=1,search_reason='search_quality_proof_verified',search_proof_json=? WHERE singleton=1 AND revision=?",
            )
            .bind(search_proof.to_string())
            .bind(expected)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(ActivationError::Conflict.into());
            }
            tx.commit().await?;
            readback(pool).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budgets() -> OperatingBudgets {
        OperatingBudgets {
            rpo_seconds: 60,
            rto_seconds: 120,
            backup_pause_seconds: 60,
            minimum_free_disk_bytes: 10 * 1024 * 1024 * 1024,
            new_paid_services_allowed: false,
            max_recurring_cost_usd: None,
        }
    }

    #[tokio::test]
    async fn review_storage_admission_requires_native_backend_before_running_gate() -> Result<()> {
        let pool = db::pool::create_pool("sqlite::memory:").await?;
        for target in [AdmissionTarget::Placement, AdmissionTarget::Search] {
            let error = attest_and_enable_target(&pool, 0, budgets(), target)
                .await
                .unwrap_err();
            assert!(matches!(
                error.downcast_ref::<ActivationError>(),
                Some(ActivationError::ProofRequired)
            ));
        }
        let status = readback(&pool).await?;
        assert_eq!(status["new_postgresql_admission_enabled"], false);
        assert_eq!(status["history_search_admission_enabled"], false);
        assert_eq!(status["native_behavioral_gate_status"], "not_run");
        assert_eq!(status["placement_trial_status"], "not_run");
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_stored_success_cannot_enable_unverified_backend() -> Result<()> {
        let pool = db::pool::create_pool("sqlite::memory:").await?;
        sqlx::query(
            "UPDATE review_storage_admission SET enabled=1,proof_json='{}',search_enabled=1,search_proof_json='{}'",
        )
        .execute(&pool)
        .await?;
        assert_eq!(enrollment_revision(&pool).await?, None);
        let status = readback(&pool).await?;
        assert_eq!(status["new_postgresql_admission_enabled"], false);
        assert_eq!(status["reason"], "native_proof_stale");
        assert_eq!(status["history_search_admission_enabled"], false);
        assert_eq!(status["search_reason"], "search_quality_proof_stale");
        assert_eq!(status["native_behavioral_gate_status"], "stale");
        assert_eq!(status["placement_trial_status"], "stale");
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_disable_is_revision_fenced_for_both_targets() -> Result<()> {
        let pool = db::pool::create_pool("sqlite::memory:").await?;
        let status = disable(&pool, 0).await?;
        assert_eq!(status["revision"], 1);
        assert_eq!(status["new_postgresql_admission_enabled"], false);
        assert_eq!(status["history_search_admission_enabled"], false);
        let error = disable(&pool, 0).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<ActivationError>(),
            Some(ActivationError::Conflict)
        ));
        let search_disabled = disable_target(&pool, 1, AdmissionTarget::Search).await?;
        assert_eq!(search_disabled["revision"], 2);
        assert_eq!(search_disabled["search_reason"], "operator_disabled");
        Ok(())
    }

    #[test]
    fn operating_budgets_missing_and_exceeded_fail_with_exact_codes() {
        for missing_key in [
            "rpo_seconds",
            "rto_seconds",
            "backup_pause_seconds",
            "minimum_free_disk_bytes",
            "new_paid_services_allowed",
        ] {
            let mut raw = serde_json::to_value(budgets()).unwrap();
            raw.as_object_mut().unwrap().remove(missing_key);
            let err = parse_and_validate_operating_budgets(&raw).unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<ActivationError>(),
                    Some(ActivationError::OperatingBudgetMissing)
                ),
                "missing {missing_key} gave {err}"
            );
        }

        let err = parse_and_validate_operating_budgets(&json!(null)).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ActivationError>(),
            Some(ActivationError::OperatingBudgetMissing)
        ));

        for invalid in [
            json!({"rpo_seconds":0,"rto_seconds":120,"backup_pause_seconds":60,"minimum_free_disk_bytes":1024,"new_paid_services_allowed":false}),
            json!({"rpo_seconds":60,"rto_seconds":0,"backup_pause_seconds":60,"minimum_free_disk_bytes":1024,"new_paid_services_allowed":false}),
            json!({"rpo_seconds":60,"rto_seconds":120,"backup_pause_seconds":0,"minimum_free_disk_bytes":1024,"new_paid_services_allowed":false}),
            json!({"rpo_seconds":60,"rto_seconds":120,"backup_pause_seconds":60,"minimum_free_disk_bytes":0,"new_paid_services_allowed":false}),
            json!({"rpo_seconds":60,"rto_seconds":120,"backup_pause_seconds":60,"minimum_free_disk_bytes":1024,"new_paid_services_allowed":true}),
            json!({"rpo_seconds":60,"rto_seconds":120,"backup_pause_seconds":60,"minimum_free_disk_bytes":1024,"new_paid_services_allowed":false,"max_recurring_cost_usd":25.0}),
        ] {
            let err = parse_and_validate_operating_budgets(&invalid).unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<ActivationError>(),
                    Some(ActivationError::OperatingBudgetExceeded)
                ),
                "invalid budget {invalid} gave {err}"
            );
        }

        let measured_over = json!({
            "backup_pause_ms": 65000.0,
            "restore_with_archive_ms": 5000.0,
            "restore_without_archive_ms": 5000.0,
            "archive_loss_interval_ms": 1000.0,
            "available_disk_bytes": 20_000_000_000_u64,
            "budgets": { "new_paid_services": 0 }
        });
        let err = validate_measured_budgets_against_recovery(&budgets(), &measured_over).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ActivationError>(),
            Some(ActivationError::OperatingBudgetExceeded)
        ));
    }

    #[test]
    fn fast_metadata_commit_with_regressed_fresh_publication_holds() {
        let comparison = json!({
            "passed": true,
            "postgresql_metadata_commit_faster": true,
            "windows": [
                {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 10.0},
                {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 12.0},
                {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 11.0},
                {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 45.0},
                {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 48.0},
                {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 47.0}
            ]
        });
        let err = validate_placement_comparison_json(&comparison).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ActivationError>(),
            Some(ActivationError::PlacementMetricRegression)
        ));
    }

    #[test]
    fn review_storage_fingerprint_binds_imported_native_harness() -> Result<()> {
        let root = tempfile::tempdir()?;
        for path in [
            "control-plane",
            "scripts",
            "docs/evidence/2026-12-08-p117/native-cutover",
            "docs/evidence/2026-12-08-p117/db",
            "docs/evidence/2026-12-08-p117/native",
            "docs/evidence/2026-12-08-p117/replay",
        ] {
            std::fs::create_dir_all(root.path().join(path))?;
        }
        let fixture = root
            .path()
            .join("docs/evidence/2026-12-08-p117/db/forge_fixture.py");
        std::fs::write(&fixture, "original harness")?;
        let before = source_fingerprint(root.path())?;
        std::fs::write(&fixture, "changed harness")?;
        assert_ne!(before, source_fingerprint(root.path())?);
        Ok(())
    }
}
