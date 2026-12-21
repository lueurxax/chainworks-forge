//! P113 shadow parity and new-run enrollment. These controls never modify an
//! existing run's frozen contract or accepted review records.
mod build;
mod gate;
mod parity;
mod proof;

use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, PgConnection, PgPool};

use crate::evidence_spool::sha256_hex;

pub use gate::{
    attest_and_enable as attest_gate_and_enable, read_gate_attestation, GateAttestation,
    GateAttestationReference, RuntimeLaneProof,
};
pub use proof::{
    check_admission, check_admission_tx, enable_admission, enable_admission_tx,
    AdmissionReleaseProof,
};

pub use build::{
    canonical_gate_profile, compiled_source_fingerprint, executing_build_identity, NativeBuild,
};

pub fn source_fingerprint(root: &std::path::Path) -> Result<String> {
    crate::review_context_fingerprint::source_fingerprint(root)
}

pub const CONTRACT_VERSION: u32 = 1;
pub const CUTOVER_POLICY_REVISION: &str = "p113-review-records-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionState {
    pub revision: i64,
    pub enabled: bool,
    pub reason: String,
    pub latest_shadow_id: Option<String>,
    pub proof_reference: Option<SourceReference>,
    #[serde(default)]
    pub gate_attestation: Option<GateAttestationReference>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShadowResult {
    pub shadow_id: String,
    pub shadow_sha256: String,
    pub run_id: RunId,
    pub review_pass_id: String,
    pub status: String,
    pub decision: String,
    pub mismatch_dimensions: Vec<String>,
    pub access_verified: bool,
    pub admission_revision: i64,
    pub expected_projection: Value,
    pub actual_projection: Value,
}

impl ShadowResult {
    /// Historical parity can release its own frozen run, but cannot prove that
    /// a new enrollment supports the current obligation contract.
    fn has_current_obligation_roles(&self) -> bool {
        [&self.expected_projection, &self.actual_projection]
            .iter()
            .all(|projection| {
                projection["review_obligation_schema_version"].as_u64() == Some(u64::from(domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION))
                    && projection["obligations"].as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        domain::review_context::ReviewObligation::from_backlog_item(item).is_ok()
                            && item.get("historical_backlog_evidence").is_none()
                    })
                })
            })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    #[error("review_context_admission_closed")]
    Closed,
    #[error("unsupported_review_context_version")]
    UnsupportedVersion,
    #[error("review_context_admission_revision_conflict")]
    RevisionConflict,
    #[error("review_context_admission_shadow_replay_conflict")]
    ReplayConflict,
    #[error("review_context_admission_invalid_proof")]
    InvalidProof,
    #[error("review_context_admission_invalid_request")]
    InvalidRequest,
}

pub async fn readback(pool: &PgPool) -> Result<AdmissionState> {
    readback_conn(&mut *pool.acquire().await?).await
}

pub async fn readback_conn(conn: &mut PgConnection) -> Result<AdmissionState> {
    let row = sqlx::query("SELECT * FROM review_context_admission WHERE singleton=1")
        .fetch_one(conn)
        .await?;
    let proof: Option<String> = row.try_get("proof_json")?;
    let gate: Option<String> = row.try_get("gate_attestation_json")?;
    Ok(AdmissionState {
        revision: row.try_get("revision")?,
        enabled: row.try_get::<i64, _>("enabled")? == 1,
        reason: row.try_get("reason")?,
        latest_shadow_id: row.try_get("latest_shadow_id")?,
        proof_reference: proof.map(|json| serde_json::from_str(&json)).transpose()?,
        gate_attestation: gate.map(|json| serde_json::from_str(&json)).transpose()?,
    })
}

/// Called in the same engine transaction that records the mismatch diagnosis.
pub async fn disable_admission_tx(
    conn: &mut PgConnection,
    reason: &str,
) -> Result<AdmissionState> {
    if reason.trim().is_empty() {
        return Err(AdmissionError::InvalidRequest.into());
    }
    sqlx::query("UPDATE review_context_admission SET revision=revision+1,enabled=0,reason=$1,proof_json=NULL,gate_attestation_json=NULL WHERE singleton=1 AND (enabled!=0 OR reason!=$2 OR proof_json IS NOT NULL OR gate_attestation_json IS NOT NULL)")
        .bind(reason).bind(reason).execute(&mut *conn).await?;
    readback_conn(conn).await
}

pub async fn disable_admission(pool: &PgPool, reason: &str) -> Result<AdmissionState> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "review_context_admission.disable")
            .await?;
    let result = disable_admission_tx(&mut tx, reason).await?;
    tx.commit().await?;
    Ok(result)
}

/// Canonical shadow projections contain `obligations`, `sources`, `avg_score`,
/// `min_score`, `blocker_count`, and `transition`. Obligations retain their full
/// qualified IDs, requirement flags, criteria and source edges. Comparing only
/// counts is deliberately insufficient. Access is a server-derived result.
pub async fn record_shadow_result_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    review_pass_id: &str,
    expected: &Value,
    projected: &Value,
    access_verified: bool,
) -> Result<ShadowResult> {
    record_shadow_observation_tx(
        conn,
        run_id,
        review_pass_id,
        review_pass_id,
        expected,
        projected,
        access_verified,
    )
    .await
}

/// A runtime delivery has an idempotency key distinct from the review pass.
/// Keep that key in the existing unique storage slot; public readback carries
/// the actual accepted review identity, not a delivery-key string.
pub async fn record_shadow_observation_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    review_pass_id: &str,
    observation_key: &str,
    expected: &Value,
    projected: &Value,
    access_verified: bool,
) -> Result<ShadowResult> {
    if review_pass_id.trim().is_empty() || observation_key.trim().is_empty() {
        return Err(AdmissionError::InvalidRequest.into());
    }
    let request_sha256 = sha256_hex(&serde_json::to_vec(&(
        run_id,
        review_pass_id,
        expected,
        projected,
        access_verified,
    ))?);
    let prior: Option<(String,String)> = sqlx::query_as("SELECT request_sha256,result_json FROM review_context_shadow_results WHERE run_id=$1 AND review_pass_id=$2")
        .bind(run_id.to_string()).bind(observation_key).fetch_optional(&mut *conn).await?;
    if let Some((hash, result)) = prior {
        if hash != request_sha256 {
            return Err(AdmissionError::ReplayConflict.into());
        }
        return Ok(serde_json::from_str(&result)?);
    }
    let (expected, actual, mut mismatches) = parity::compare(expected, projected, run_id);
    if !access_verified {
        mismatches.push("source_access".into());
    }
    for (label, projection) in [
        ("expected_sources", &expected),
        ("projected_sources", &actual),
    ] {
        if parity::verify_sources(conn, projection, run_id)
            .await
            .is_err()
        {
            mismatches.push(label.into());
        }
    }
    mismatches.sort();
    mismatches.dedup();
    let passed = mismatches.is_empty();
    let state = readback_conn(conn).await?;
    let shadow_id = uuid::Uuid::new_v4().to_string();
    let mut result = ShadowResult {
        shadow_id: shadow_id.clone(),
        shadow_sha256: String::new(),
        run_id,
        review_pass_id: review_pass_id.into(),
        status: if passed { "pass" } else { "fail" }.into(),
        decision: if passed { "release" } else { "hold" }.into(),
        mismatch_dimensions: mismatches,
        access_verified,
        admission_revision: state.revision + 1,
        expected_projection: expected,
        actual_projection: actual,
    };
    // Excludes its own digest; all other proof fields are bound by this hash.
    result.shadow_sha256 = sha256_hex(&serde_json::to_vec(&result)?);
    sqlx::query("INSERT INTO review_context_shadow_results VALUES ($1,$2,$3,$4,$5)")
        .bind(&shadow_id)
        .bind(run_id.to_string())
        .bind(observation_key)
        .bind(request_sha256)
        .bind(serde_json::to_string(&result)?)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE review_context_admission SET revision=$1,latest_shadow_id=$2,enabled=$3,reason=$4,proof_json=$5,gate_attestation_json=$6 WHERE singleton=1")
        .bind(result.admission_revision).bind(&shadow_id).bind(i64::from(passed && state.enabled))
        .bind(if passed {if state.enabled {"enabled"}else{"release_proof_required"}}else{"shadow_parity_mismatch"})
        .bind(if passed {state.proof_reference.map(|p|serde_json::to_string(&p)).transpose()?}else{None})
        .bind(if passed {state.gate_attestation.map(|proof|serde_json::to_string(&proof)).transpose()?}else{None})
        .execute(conn).await?;
    Ok(result)
}

pub async fn read_shadow(pool: &PgPool, shadow_id: &str) -> Result<Option<ShadowResult>> {
    read_shadow_conn(&mut *pool.acquire().await?, shadow_id).await
}

async fn read_shadow_conn(
    conn: &mut PgConnection,
    shadow_id: &str,
) -> Result<Option<ShadowResult>> {
    let body: Option<String> = sqlx::query_scalar(
        "SELECT result_json FROM review_context_shadow_results WHERE shadow_id=$1",
    )
    .bind(shadow_id)
    .fetch_optional(conn)
    .await?;
    body.map(|body| Ok(serde_json::from_str(&body)?))
        .transpose()
}
