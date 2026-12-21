//! Admission is changed only after the fixed native gate executes successfully.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use db::review_storage::search::admission;
use sqlx::PgPool;

#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    #[error("review_storage_native_proof_required")]
    ProofRequired,
    #[error("review_storage_gate_failed")]
    GateFailed,
    #[error("review_storage_attestation_cleanup_unconfirmed")]
    CleanupUnconfirmed,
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

pub use admission::Target as AdmissionTarget;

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
    db::review_storage::recovery::validate_supported_operating_budgets(
        budgets.rpo_seconds,
        budgets.rto_seconds,
        budgets.backup_pause_seconds,
        budgets.minimum_free_disk_bytes,
        budgets.new_paid_services_allowed,
        budgets.max_recurring_cost_usd,
    )
    .map_err(|_| ActivationError::OperatingBudgetExceeded)?;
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

pub(crate) const REVISION: &str = "review-storage-postgresql-only-v6";
pub(crate) const DECLARATION: &str = "9f6665c255ae849311a583b929cdc9fe819bd23a07dff34a080a72b6a0bf3adb";
const REFERENCE_SHA: &str = "dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267";
const REFERENCE: &[u8] = include_bytes!("../../../../docs/evidence/review-storage/postgres-transition/postgresql-reference-v1.json");

fn digest_shape(value: &Value) -> bool {
    value.as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// The owner replays the raw observations before returning. Independently
/// enforce the registered population and all terminal comparisons in Rust.
pub fn validate_placement_comparison_json(report: &Value) -> Result<()> {
    fn valid(report: &Value) -> Option<()> {
        if report["schema_version"] != "review_storage_comparison_v6"
            || report["phase"] != "load" || report["passed"] != true
            || report["revision"] != REVISION || report["declaration_sha256"] != DECLARATION
            || report["failures"].as_array()?.len() != 0 || report["regressions"].as_array()?.len() != 0
            || report["reference_sha256"] != REFERENCE_SHA || report["metrics"].as_object()?.len() != 16
        {
            return None;
        }
        let windows = report["windows"].as_array()?;
        use sha2::{Digest, Sha256};
        if windows.len() != 20 || format!("{:x}", Sha256::digest(REFERENCE)) != REFERENCE_SHA { return None; }
        let reference: Value = serde_json::from_slice(REFERENCE).ok()?;
        let mut rows = windows.iter();
        let mut identities = std::collections::HashSet::new();
        let mut reply_diagnostics = Vec::new();
        let mut last_end = 0;
        for tier in [10_u64, 1] {
            for pair in 1..=10 {
                let row = rows.next()?;
                let start = row["started_ns"].as_u64()?;
                let end = row["ended_ns"].as_u64()?;
                if row["directory"] != format!("{tier}-{pair}-P") || row["backend"] != "postgresql_v1"
                    || row["concurrency"] != tier || row["active_acp"] != tier*2
                    || start <= last_end || end <= start || !identities.insert(row["instance"].as_str()?)
                    || !digest_shape(&row["window_sha256"])
                { return None; }
                last_end = end;
                let observed = |ms: f64, bound: f64| {
                    ms.is_finite() && ms >= 0.0 && ms < bound
                };
                if row["errors"] != 0 { return None; }
                for v in [&row["writer_queue"]["p95_ms"], &row["writer_lock"]["p95_ms"],
                          &row["run_list_p95_ms"], &row["global_lock_p95_max_ms"]] {
                    if !observed(v.as_f64()?, 500.0) { return None; }
                }
                for kind in ["retry","approve"] {
                    let command = &row["operator"][kind];
                    if !observed(command["response"]["p95_ms"].as_f64()?, 2000.0) { return None; }
                    for key in ["effect","response"] {
                        let interval = &command[key];
                        let mut prior = 0.0;
                        if interval["count"] != 20 { return None; }
                        for stat in ["p50_ms","p95_ms","p99_ms","max_ms"] {
                            let duration = interval[stat].as_f64()?;
                            if !duration.is_finite() || duration < prior { return None; }
                            prior = duration;
                        }
                    }
                }
                let latency = row["fresh_publication_p95_ms"].as_f64()?;
                if !latency.is_finite() || latency < 0.0 { return None; }
                if tier == 10 && latency >= reference["publication_p95_limit_ms"].as_f64()? { return None; }
                let shutdown = &row["shutdown"];
                if shutdown["passed"] != true || shutdown["interrupted"] != tier*2
                    || shutdown["resumed_receipts"] != tier*2 || shutdown["rejected_without_effect"] != 1
                    || shutdown["accepted"] != tier*40 || row["runtime_events"]["blocking"] != json!([])
                    || row["wal_peak_bytes"].as_u64()? >= 128 * 1024 * 1024
                { return None; }
            }
            for kind in ["retry","approve"] {
                for endpoint in ["response","effect"] {
                    for rank in [95,99] {
                        let key = format!("{tier}:{kind}:{endpoint}:p{rank}");
                        let metric = &report["metrics"][&key];
                        let baseline = &reference["metrics"][&key];
                        let control = baseline["reference_ms"].as_f64()?;
                        let measured = metric["candidate_ms"].as_f64()?;
                        let spread = baseline["spread_ms"].as_f64()?;
                        let limit = baseline["limit_ms"].as_f64()?;
                        let required = endpoint == "effect";
                        if metric["count"] != 200 || metric["required"] != required
                            || metric["reference_ms"] != baseline["reference_ms"]
                            || metric["spread_ms"] != baseline["spread_ms"] || baseline["required"] != required
                            || [control, measured, spread, limit].iter().any(|t| !t.is_finite() || *t < 0.0)
                            || metric["within"] != (measured <= limit)
                            || metric["limit_ms"].as_f64()? != limit
                            || metric["difference_ms"].as_f64()? != measured - control { return None; }
                        if measured > limit {
                            if required { return None; }
                            reply_diagnostics.push(format!("{tier}:{kind}:response:p{rank}"));
                        }
                    }
                }
            }
        }
        (report["response_diagnostics"] == json!(reply_diagnostics)).then_some(())
    }
    valid(report).ok_or_else(|| ActivationError::PlacementMetricRegression.into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GateReceipt {
    schema_version: String,
    revision: String,
    declaration_sha256: String,
    credential_mode: String,
    registration_sha256: String,
    reference_sha256: String,
    installation: String,
    installation_sha256: String,
    normalization_sha256: String,
    dependency_tree_sha256: String,
    matrices_sha256: String,
    execution_sha256: String,
    accepted_manifest_sha256: String,
    behavior_counts: Value,
    normalization: String,
    source_sha256: String,
    binary_sha256: String,
    behavior: String,
    load: String,
    recovery: String,
    production_eligible: bool,
    bilingual_search_sha256: String,
    budgets: OperatingBudgets,
    evidence_directory: String,
}

mod fingerprint;
mod gate_job;
pub fn request_gate_shutdown() {
    gate_job::JOBS.stop();
}

pub async fn drain_gate_jobs() -> Result<()> {
    gate_job::JOBS.shutdown().await
}
use fingerprint::digest_file;
pub use fingerprint::source_fingerprint;

/// Identity of the P115 source set recorded by engine/build.rs at compilation.
pub fn compiled_source_fingerprint() -> &'static str {
    env!("CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE")
}

fn source_root() -> Result<&'static Path> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("review storage source root")
}

fn production_scopes() -> impl Iterator<Item = String> {
    [
        "operator", "denial-control", "installation", "identity-initial", "identity-final",
        "outage", "packaged-initial", "packaged-final",
    ]
    .into_iter()
    .map(String::from)
    .chain([10, 1].into_iter().flat_map(|tier| (1..=10).map(move |window| format!("{tier}-{window}-p"))))
}

// Python has replayed and compared the retained recordings before attestation.
// Independently reject a stale or contradictory verdict at the activation boundary.
fn verified_execution_boundary(trace: &Value) -> bool {
    let (Some(gaps), Some(scopes)) = (trace["trace_gaps"].as_array(), trace["observations"].as_object()) else {
        return false;
    };
    let allowed: Vec<&str> = serde_json::from_str(include_str!(
        "../../../../scripts/review-storage-coverage-gaps.json"
    )).expect("compiled list of observation gaps");
    trace["schema_version"] == "review_storage_execution_boundary_final_v6"
        && trace["passed"] == true
        && trace["operator_verified"] == true
        && trace.get("evidence_error").is_none()
        && trace["evidence_errors"] == json!([])
        && trace["hold_reasons"] == json!([])
        && trace["sqlite_physical_lock_count"].as_u64() == Some(0)
        && scopes.len() == production_scopes().count()
        && production_scopes().all(|scope| scopes.get(&scope).is_some_and(|row| row["attempts"].as_u64() == Some(0)))
        && gaps.iter().all(|gap| gap.as_str().and_then(|s| s.rsplit(':').next()).is_some_and(|code| allowed.contains(&code)))
        && trace["trace_complete"] == gaps.is_empty()
        && trace["diagnostics"] == if gaps.is_empty() { json!([]) } else { json!(["execution_trace_incomplete"]) }
}

fn proof_matches_current_build(proof: &Value) -> Result<bool> {
    let root = source_root()?;
    Ok(proof["revision"] == REVISION && proof["declaration_sha256"] == DECLARATION
        && proof["behavior"] == "pass" && proof["recovery"] == "pass"
        && proof["normalization"] == "pass" && proof["load"] == "pass"
        && proof["installation"] == "pass" && proof["reference_sha256"] == REFERENCE_SHA
        && ["registration_sha256","installation_sha256","normalization_sha256","dependency_tree_sha256","matrices_sha256","execution_sha256"]
            .iter().all(|key| digest_shape(&proof[*key]))
        && proof["source_sha256"].as_str() == Some(env!("CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE"))
        && proof["source_sha256"].as_str() == Some(source_fingerprint(root)?.as_str())
        && proof["binary_sha256"].as_str() == Some(digest_file(&std::env::current_exe()?)?.as_str()))
}

async fn search_proof_work<F>(
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    work: F,
) -> Result<bool>
where
    F: FnOnce() -> Result<bool> + Send + 'static,
{
    let permit = permits.try_acquire_owned().map_err(|_| anyhow::anyhow!("search_overloaded"))?;
    let job = tokio::task::spawn_blocking(move || {
        // The physical verifier owns capacity, including after its caller
        // times out or is cancelled. No unbounded blocking-job queue is built.
        let _permit = permit;
        work()
    });
    tokio::time::timeout(db::review_storage::REMOTE_DEADLINE, job).await
        .map_err(|_| anyhow::anyhow!("search_overloaded"))?
        .map_err(|_| anyhow::anyhow!("search_overloaded"))?
}

async fn search_enrollment_verified(pool: &PgPool, proof_raw: Option<&str>) -> Result<bool> {
    if !db::review_storage::backend_is_production_verified(pool).await? {
        return Ok(false);
    }
    let Some(proof) = proof_raw.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return Ok(false);
    };
    static PROOF_WORK: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    let permits = PROOF_WORK.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(1))).clone();
    search_proof_work(permits, move || {
        let Some(raw) = proof["bilingual_search_evidence"].as_str() else { return Ok(false); };
        if raw.len() > 65_536
            || proof["bilingual_search_sha256"].as_str()
                != Some(db::evidence_spool::sha256_hex(raw.as_bytes()).as_str())
            || !proof_matches_current_build(&proof)?
        {
            return Ok(false);
        }
        let Ok(report) = db::review_storage::search::verify_bilingual_quality(raw.as_bytes())
            else { return Ok(false); };
        Ok(serde_json::to_value(report)? == proof["bilingual_search_quality"])
    }).await
}

/// A server-owned permit for the public delivery path. The DB layer repeats
/// this revision check under its final source-policy release transaction.
pub async fn require_search_admission(pool: &PgPool) -> Result<i64> {
    if std::env::var("MODE").as_deref() == Ok("test")
        && db::review_storage::is_fixture_backend(pool).await?
    {
        // Only the daemon's validated, explicitly isolated fixture binding can
        // use this sentinel. A request or stored success flag cannot select it.
        return Ok(-1);
    }
    let row = admission::read(pool).await?;
    anyhow::ensure!(row.search_enabled
        && search_enrollment_verified(pool, row.search_proof_json.as_deref()).await?,
        ActivationError::SearchQualityProofRequired);
    Ok(row.revision)
}

pub async fn readback(pool: &PgPool) -> Result<Value> {
    let row = admission::read(pool).await?;
    let effective_enabled = verified_revision(pool, &row).await?.is_some();
    let proof_raw = row.proof_json;
    let stored_enabled = row.enabled;

    let search_proof_raw = row.search_proof_json;
    let stored_search_enabled = row.search_enabled;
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
        "revision": row.revision,
        "new_postgresql_admission_enabled": effective_enabled,
        "reason": if stored_enabled && !effective_enabled {
            "native_proof_stale".to_owned()
        } else {
            row.reason
        },
        "proof": parsed_proof,
        "history_search_admission_enabled": effective_search_enabled,
        "search_reason": if stored_search_enabled && !effective_search_enabled {
            "search_quality_proof_stale".to_owned()
        } else {
            row.search_reason
        },
        "search_proof": parsed_search_proof,
        "native_behavioral_gate_status": native_behavioral_gate_status,
        "placement_trial_status": placement_trial_status,
    }))
}

pub async fn disable(pool: &PgPool, expected: i64) -> Result<Value> {
    disable_target(pool, expected, AdmissionTarget::Placement).await
}

pub async fn disable_target(
    pool: &PgPool,
    expected: i64,
    target: AdmissionTarget,
) -> Result<Value> {
    let changed = admission::commit_owned(pool, expected, admission::Change::Disable(target)).await?;
    anyhow::ensure!(changed, ActivationError::Conflict);
    readback(pool).await
}

/// Verify the immutable executable and current source outside the command
/// transaction. The new run rechecks this revision during insertion.
pub async fn enrollment_revision(pool: &PgPool) -> Result<Option<i64>> {
    let row = admission::read(pool).await?;
    verified_revision(pool, &row).await
}

async fn verified_revision(pool: &PgPool, row: &admission::Admission) -> Result<Option<i64>> {
    if !row.enabled || !db::review_storage::backend_is_production_verified(pool).await? {
        return Ok(None);
    }
    let Some(proof) = row.proof_json.as_deref().and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return Ok(None);
    };
    if !proof_matches_current_build(&proof)? {
        return Ok(None);
    }
    Ok(Some(row.revision))
}

pub async fn start_permit(pool: &PgPool) -> Result<admission::StartPermit> {
    let row = admission::read(pool).await?;
    if std::env::var("MODE").as_deref() != Ok("test")
        || !db::review_storage::is_fixture_backend(pool).await?
    {
        anyhow::ensure!(verified_revision(pool, &row).await? == Some(row.revision),
            ActivationError::ProofRequired);
    }
    admission::StartPermit::bind(pool, row).await
}

pub async fn attest_and_enable_from_json(
    pool: &PgPool,
    expected: i64,
    raw_budgets: Value,
    target: AdmissionTarget,
) -> Result<Value> {
    let budgets = parse_and_validate_operating_budgets(&raw_budgets)?;
    attest_and_enable_target(pool, expected, budgets, target).await
}

pub async fn attest_and_enable(
    pool: &PgPool,
    expected: i64,
    budgets: OperatingBudgets,
) -> Result<Value> {
    attest_and_enable_target(pool, expected, budgets, AdmissionTarget::Placement).await
}

pub async fn attest_and_enable_target(
    pool: &PgPool,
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
    let lock = admission::attestation_lock_base(pool).await?;
    gate_job::JOBS.run(root, &directory, &executable, Duration::from_secs(5 * 60 * 60), &lock).await?;
    if before != source_fingerprint(root)? {
        return Err(ActivationError::SourceChanged.into());
    }
    let path = directory.join("receipt.json");
    anyhow::ensure!(
        std::fs::metadata(&path)?.len() <= 65536,
        "invalid_gate_receipt"
    );
    let receipt: GateReceipt = serde_json::from_slice(&std::fs::read(path)?)?;
    if receipt.schema_version != "review_storage_gate_receipt_v6"
        || receipt.revision != REVISION || receipt.declaration_sha256 != DECLARATION
        || receipt.credential_mode != "provisioned-read-only" || receipt.normalization != "pass"
        || receipt.accepted_manifest_sha256.len() != 64
        || receipt.behavior_counts.as_object().is_none_or(|v| v.len() != 1)
        || !receipt.behavior_counts["postgresql"].as_object()
            .is_some_and(|map| !map.is_empty() && map.values().all(|v| v.as_u64().unwrap_or(0) > 0))
        || receipt.registration_sha256 != digest_file(&directory.join("trial.json"))?
        || receipt.reference_sha256 != REFERENCE_SHA || receipt.installation != "pass"
        || receipt.installation_sha256 != digest_file(&directory.join("installation.json"))?
        || receipt.normalization_sha256 != digest_file(&directory.join("normalization-measurements.json"))?
        || receipt.dependency_tree_sha256 != digest_file(&directory.join("dependency-tree.log"))?
        || receipt.matrices_sha256 != digest_file(&directory.join("matrix-replay.json"))?
        || receipt.execution_sha256 != digest_file(&directory.join("execution-boundary-final.json"))?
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
    let comparison: Value = serde_json::from_slice(
        &std::fs::read(directory.join("load/comparison.json"))?)?;
    let replay: Value = serde_json::from_slice(&std::fs::read(directory.join("matrix-replay.json"))?)?;
    let trace: Value = serde_json::from_slice(&std::fs::read(directory.join("execution-boundary-final.json"))?)?;
    let registration: Value = serde_json::from_slice(&std::fs::read(directory.join("trial.json"))?)?;
    let installation: Value = serde_json::from_slice(&std::fs::read(directory.join("installation.json"))?)?;
    anyhow::ensure!(registration["revision"] == REVISION && registration["declaration_sha256"] == DECLARATION
        && registration["binary_sha256"] == binary && registration["source_sha256"] == before
        && registration["peer_sha256"] == digest_file(&directory.join("load-peer"))?
        && registration["profile"]["peer"] == "confined_native_load_peer_v1"
        && registration["profile"]["postgresql_isolation"] == "fresh_initdb_per_window"
        && registration["profile"]["server_schedule"] == "before_initdb_wait_while_1m_load_at_or_above_logical_cpus"
        && registration["seeds"]["P"] == receipt.accepted_manifest_sha256
        && registration["reference_sha256"] == REFERENCE_SHA && replay["reference_sha256"] == REFERENCE_SHA
        && registration["profile"]["windows_per_profile"] == 10
        && installation["passed"] == true && installation["binary_sha256"] == binary
        && installation["source_sha256"] == before && installation["revision"] == REVISION
        && replay["qualification_owners_sha256"] == digest_file(&directory.join("load-owners.json"))?
        && comparison["response_diagnostics"] == replay["response_diagnostics"]
        && comparison["registration_sha256"] == digest_file(&directory.join("load/registration.json"))?
        && comparison["reference_sha256"] == REFERENCE_SHA
        && replay["qualification_sha256"] == digest_file(&directory.join("load/comparison.json"))?
        && replay["revision"] == REVISION && replay["passed"] == true && replay["windows"] == 20
        && replay["runtime_verified_windows"] == 20 && replay["runtime_failures"] == json!([])
        && trace["source_sha256"] == before && trace["binary_sha256"] == binary
        && verified_execution_boundary(&trace),
        ActivationError::ProofRequired);
    validate_placement_comparison_json(&comparison)?;
    let recovery: Value = serde_json::from_slice(
        &std::fs::read(directory.join("recovery-measurements.json"))?)?;
    validate_measured_budgets_against_recovery(&budgets, &recovery)?;
    if !db::review_storage::backend_is_production_verified(pool).await? {
        return Err(ActivationError::ProofRequired.into());
    }
    let mut proof = json!({
        "revision": REVISION,
        "declaration_sha256": DECLARATION,
        "normalization": receipt.normalization,
        "registration_sha256": receipt.registration_sha256,
        "reference_sha256": receipt.reference_sha256,
        "installation": receipt.installation,
        "installation_sha256": receipt.installation_sha256,
        "normalization_sha256": receipt.normalization_sha256,
        "dependency_tree_sha256": receipt.dependency_tree_sha256,
        "matrices_sha256": receipt.matrices_sha256,
        "execution_sha256": receipt.execution_sha256,
        "source_sha256": before,
        "binary_sha256": binary,
        "evidence_directory": directory,
        "budgets": budgets,
        "behavior": receipt.behavior,
        "load": receipt.load,
        "recovery": receipt.recovery,
        "bilingual_search_sha256": receipt.bilingual_search_sha256,
    });
    let quality = directory.join("bilingual-search.json");
    let metadata = std::fs::symlink_metadata(&quality)?;
    anyhow::ensure!(metadata.is_file() && metadata.len()<=65_536,
        ActivationError::SearchQualityProofRequired);
    let bytes = std::fs::read(&quality)?;
    anyhow::ensure!(bytes.len()<=65_536 &&
        db::evidence_spool::sha256_hex(&bytes) == receipt.bilingual_search_sha256,
        ActivationError::SearchQualityProofRequired);
    let report = db::review_storage::search::verify_bilingual_quality(&bytes)
        .map_err(|_| ActivationError::SearchQualityProofRequired)?;
    if matches!(target, AdmissionTarget::Search) {
        proof["bilingual_search_quality"] = serde_json::to_value(report)?;
        proof["bilingual_search_evidence"] = String::from_utf8(bytes)?.into();
    }
    if !proof_matches_current_build(&proof)? {
        return Err(ActivationError::SourceChanged.into());
    }
    let changed = admission::commit_owned(pool, expected, admission::Change::Attest(target,&proof)).await?;
    anyhow::ensure!(changed, ActivationError::Conflict);
    readback(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_observation_loss_is_diagnostic_for_the_current_production_proof() {
        let mut records = serde_json::Map::new();
        for name in production_scopes() {
            records.insert(name, json!({"attempts":0}));
        }
        let mut evidence = json!({
            "schema_version":"review_storage_execution_boundary_final_v6",
            "passed":true, "operator_verified":true, "sqlite_physical_lock_count":0,
            "observations":records, "evidence_errors":[], "hold_reasons":[],
            "trace_complete":false, "trace_gaps":["operator:api_including_memory_and_pre_vfs"],
            "diagnostics":["execution_trace_incomplete"]
        });
        assert!(verified_execution_boundary(&evidence));
        for (field, invalid) in [
            ("schema_version", json!("review_storage_execution_boundary_final_v5")),
            ("passed", json!(false)),
            ("operator_verified", json!(false)),
            ("sqlite_physical_lock_count", json!(1)),
            ("evidence_errors", json!(["matrix_replay_unverified"])),
            ("hold_reasons", json!(["sqlite_execution_dependency"])),
            ("diagnostics", json!([])),
            ("trace_complete", json!(true)),
            ("trace_gaps", json!(["operator:es_digest_mismatch"])),
            ("trace_gaps", json!(["outage:unknown"])),
            ("observations", json!({})),
        ] {
            let mut changed = evidence.clone();
            changed[field] = invalid;
            assert!(!verified_execution_boundary(&changed), "{field}");
        }
        evidence["trace_gaps"] = json!([]);
        evidence["trace_complete"] = true.into();
        evidence["diagnostics"] = json!([]);
        assert!(verified_execution_boundary(&evidence));
        evidence["observations"]["10-1-p"]["attempts"] = 1.into();
        assert!(!verified_execution_boundary(&evidence));
    }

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
    async fn review_storage_search_proof_keeps_runtime_available() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let task = tokio::spawn(search_proof_work(std::sync::Arc::new(tokio::sync::Semaphore::new(1)), move || {
            let _ = entered.send(());
            Ok(blocked.recv_timeout(std::time::Duration::from_secs(5)).is_ok())
        }));
        waiting.await?;
        // This must complete while the verifier still waits. On a current-thread
        // runtime an inline verifier instead waits for its five-second fallback.
        let value: i64 = sqlx::query_scalar("SELECT 1::bigint").fetch_one(&pool).await?;
        assert_eq!(value, 1);
        let _ = release.send(());
        assert!(task.await??, "the proof verifier blocked an independent PostgreSQL request");
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_search_proof_retains_capacity_after_caller_abort() -> Result<()> {
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let task = tokio::spawn(search_proof_work(permits.clone(), move || {
            let _ = entered.send(());
            let _ = blocked.recv_timeout(std::time::Duration::from_secs(5));
            Ok(true)
        }));
        waiting.await?;
        task.abort();
        let _ = task.await;
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..16 {
            let starts = starts.clone();
            let result = search_proof_work(permits.clone(), move || {
                starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(true)
            }).await;
            assert_eq!(result.unwrap_err().to_string(), "search_overloaded");
        }
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 0);
        let _ = release.send(());
        let permit = tokio::time::timeout(std::time::Duration::from_secs(2), permits.acquire()).await??;
        drop(permit);
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_admission_requires_native_backend_before_running_gate() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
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
        let pool = crate::pg_fixture::registered("").await?;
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
        let pool = crate::pg_fixture::registered("").await?;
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
    fn review_storage_attestation_rejects_budgets_not_enforced_by_live_lifecycle() {
        for field in ["rpo_seconds", "rto_seconds", "backup_pause_seconds", "minimum_free_disk_bytes"] {
            let mut raw = serde_json::to_value(budgets()).unwrap();
            raw[field] = json!(1);
            let error = parse_and_validate_operating_budgets(&raw)
                .expect_err("unsupported lifecycle budget must not be attested");
            assert!(matches!(error.downcast_ref::<ActivationError>(),
                Some(ActivationError::OperatingBudgetExceeded)), "{field}: {error}");
        }
        let mut larger_reserve = budgets();
        larger_reserve.minimum_free_disk_bytes *= 2;
        assert!(validate_operating_budgets(&larger_reserve).is_err(),
            "live backup must not attest a disk reserve it does not enforce");
        assert!(validate_operating_budgets(&budgets()).is_ok());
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
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
        let output = std::process::Command::new("python3")
            .args(["-B", "-c", "import json,runpy,sys; print(json.dumps(runpy.run_path(sys.argv[1])['native_reader_fixture']()))"])
            .arg(root.join("scripts/review-storage-v6-test.py"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let mut comparison: Value = serde_json::from_slice(&output.stdout).unwrap();
        validate_placement_comparison_json(&comparison).expect("Python v6 comparison");
        comparison["postgresql_metadata_commit_faster"] = true.into();
        comparison["windows"][0]["fresh_publication_p95_ms"] = 439.into();
        let err = validate_placement_comparison_json(&comparison).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ActivationError>(),
            Some(ActivationError::PlacementMetricRegression)
        ));
    }

    #[test]
    fn review_storage_python_and_native_fingerprints_match() -> Result<()> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
        let output = std::process::Command::new("python3").arg("-c")
            .arg("import runpy,sys; print(runpy.run_path(sys.argv[1])['fingerprint']())")
            .arg(root.join("scripts/review-storage-gate.py")).output()?;
        anyhow::ensure!(output.status.success(), "Python fingerprint failed: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8(output.stdout)?.trim(), source_fingerprint(root)?,
            "the gate receipt must attest the same source set as the compiled native admission boundary");
        Ok(())
    }

    #[test]
    fn review_storage_fingerprint_binds_imported_native_harness() -> Result<()> {
        let root = tempfile::tempdir()?;
        for directory in ["control-plane", "scripts"] {
            std::fs::create_dir(root.path().join(directory))?;
        }
        // Every live Python import and the pre-registered numerical control
        // participates even when there are no historical worktrees or results.
        for input in [
            "scripts/review_storage_fixture.py",
            "scripts/review_storage_pg/approval.py",
            "scripts/review-storage-installation.py",
            "docs/evidence/2026-12-08-p117/native-cutover/source_fixture.py",
            "control-plane/crates/db/src/session_store/reader/migration_checks.sql",
            "control-plane/crates/db/src/session_store/relational/catalog.json",
            "control-plane/crates/db/src/repos/rollout_contract_checks.rs",
            "docs/evidence/2026-12-08-p117/native-cutover/peer.py",
            "docs/evidence/review-storage/postgres-transition/postgresql-reference-v1.json",
        ] {
            let path = root.path().join(input);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, "original")?;
            let before = source_fingerprint(root.path())?;
            std::fs::write(&path, "changed")?;
            assert_ne!(before, source_fingerprint(root.path())?, "{input}");
        }
        let current = source_fingerprint(root.path())?;
        for retired in [
            "docs/evidence/2026-12-08-p117/db/forge_fixture.py",
            "control-plane/crates/db/migrations/087_p083_001_artifact_lineage_report_kind.sql",
            "control-plane/crates/db/historical-migrations/137_human_files.sql",
            "docs/evidence/review-storage/postgres-advance/gate-76/receipt.json",
        ] {
            let path = root.path().join(retired);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, "inert historical fixture")?;
            assert_eq!(current, source_fingerprint(root.path())?, "{retired}");
        }
        Ok(())
    }
}
