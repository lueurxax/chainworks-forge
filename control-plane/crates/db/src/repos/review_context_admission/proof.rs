use anyhow::Result;
use domain::review_context::SourceReference;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};

use crate::{
    evidence_spool::sha256_hex, repos::review_context::verify_source_tx,
    writer::begin_repository_transaction,
};

use super::{
    read_shadow_conn, readback_conn, AdmissionError, AdmissionState, CONTRACT_VERSION,
    CUTOVER_POLICY_REVISION,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionReleaseProof {
    pub schema_version: String,
    pub contract_version: u32,
    #[serde(default)]
    pub build_identity: String,
    pub cutover_policy_revision: String,
    pub gate: String,
    pub gate_passed: bool,
    pub shadow_id: String,
    pub shadow_sha256: String,
    pub admission_revision: i64,
    pub status: String,
    pub decision: String,
}

async fn verify_proof(
    conn: &mut SqliteConnection,
    source: &SourceReference,
) -> Result<AdmissionReleaseProof> {
    let record = verify_source_tx(conn, source).await?;
    if record.agent_execution_id.is_some() {
        return Err(AdmissionError::InvalidProof.into());
    }
    let proof: AdmissionReleaseProof =
        serde_json::from_str(&record.content).map_err(|_| AdmissionError::InvalidProof)?;
    let shadow = read_shadow_conn(conn, &proof.shadow_id)
        .await?
        .ok_or(AdmissionError::InvalidProof)?;
    let mut hashed_shadow = shadow.clone();
    hashed_shadow.shadow_sha256.clear();
    if sha256_hex(&serde_json::to_vec(&hashed_shadow)?) != shadow.shadow_sha256 {
        return Err(AdmissionError::InvalidProof.into());
    }
    if proof.schema_version != "p113_review_context_admission_v1"
        || proof.contract_version != CONTRACT_VERSION
        || proof.build_identity != super::executing_build_identity()?
        || proof.cutover_policy_revision != CUTOVER_POLICY_REVISION
        || proof.gate != "review-context"
        || !proof.gate_passed
        || proof.status != "pass"
        || proof.decision != "release"
        || shadow.status != "pass"
        || shadow.decision != "release"
        || !shadow.has_current_obligation_roles()
        || !shadow.access_verified
        || !shadow.mismatch_dimensions.is_empty()
        || shadow.shadow_sha256 != proof.shadow_sha256
        || shadow.run_id != source.run_id
        || shadow.admission_revision != proof.admission_revision
    {
        return Err(AdmissionError::InvalidProof.into());
    }
    Ok(proof)
}

pub async fn enable_admission(
    pool: &SqlitePool,
    expected_revision: i64,
    source: &SourceReference,
) -> Result<AdmissionState> {
    let mut tx = begin_repository_transaction(pool, "review_context_admission.enable").await?;
    let result = enable_admission_tx(&mut tx, expected_revision, source).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn enable_admission_tx(
    conn: &mut SqliteConnection,
    expected_revision: i64,
    source: &SourceReference,
) -> Result<AdmissionState> {
    if expected_revision < 0 || expected_revision == i64::MAX {
        return Err(AdmissionError::InvalidRequest.into());
    }
    let state = readback_conn(conn).await?;
    // Immediate duplicate delivery returns the existing result without another
    // revision increment. A later close or shadow change defeats this shortcut.
    if state.enabled
        && state.proof_reference.as_ref() == Some(source)
        && state.revision == expected_revision + 1
    {
        verify_proof(conn, source).await?;
        return Ok(state);
    }
    if state.revision != expected_revision {
        return Err(AdmissionError::RevisionConflict.into());
    }
    let proof = verify_proof(conn, source).await?;
    if proof.admission_revision != expected_revision
        || state.latest_shadow_id.as_deref() != Some(proof.shadow_id.as_str())
    {
        return Err(AdmissionError::InvalidProof.into());
    }
    sqlx::query("UPDATE review_context_admission SET revision=revision+1,enabled=1,reason='enabled',proof_json=?,gate_attestation_json=NULL WHERE singleton=1 AND revision=?")
        .bind(serde_json::to_string(source)?).bind(expected_revision).execute(&mut *conn).await?;
    readback_conn(conn).await
}

/// Use only at new enrollment. Resume obeys the run's already frozen version.
pub async fn check_admission(pool: &SqlitePool, requested_version: Option<u32>) -> Result<()> {
    check_admission_tx(&mut *pool.acquire().await?, requested_version).await
}

/// StartRun calls this while holding its enrollment write transaction so a
/// concurrent mismatch/disable cannot race the creation of a v1 run.
pub async fn check_admission_tx(
    conn: &mut SqliteConnection,
    requested_version: Option<u32>,
) -> Result<()> {
    let Some(version) = requested_version else {
        return Ok(());
    };
    if version != CONTRACT_VERSION {
        return Err(AdmissionError::UnsupportedVersion.into());
    }
    let state = readback_conn(conn).await?;
    if !state.enabled {
        return Err(AdmissionError::Closed.into());
    }
    match (state.proof_reference, state.gate_attestation) {
        (Some(source), None) => {
            verify_proof(conn, &source).await?;
        }
        (None, Some(reference)) => {
            let receipt =
                super::gate::verify_gate_attestation_tx(conn, &reference, state.revision).await?;
            receipt.verify_deployment()?;
        }
        _ => return Err(AdmissionError::InvalidProof.into()),
    }
    Ok(())
}
