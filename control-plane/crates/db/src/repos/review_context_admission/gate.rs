//! Native gate attestations have no synthetic workflow/stage dependency. Only
//! the engine's fixed gate runner publishes these; MCP accepts no receipt body.
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};

use super::{readback_conn, AdmissionError, AdmissionState, ShadowResult};
use crate::{evidence_spool::sha256_hex, writer::begin_repository_transaction};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateAttestationReference {
    pub attestation_id: String,
    pub receipt_sha256: String,
    pub accepted_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeLaneProof {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_build: Option<super::NativeBuild>,
    pub schema_version: String,
    pub transport: String,
    pub status: String,
    pub decision: String,
    pub run_id: RunId,
    pub review_pass_id: String,
    pub shadow_id: String,
    pub shadow_sha256: String,
    pub admission_revision: i64,
    pub ordinary_input_count: u64,
    pub split_input_count: u64,
    pub initial_normalizer: bool,
    pub source_restored: bool,
    pub scope_count: u64,
    pub shadow_result: ShadowResult,
    pub source_refs: Vec<SourceReference>,
    pub shadow_results: Vec<ShadowResult>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateAttestation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_daemon_build: Option<super::NativeBuild>,
    pub schema_version: String,
    pub contract_version: u32,
    pub cutover_policy_revision: String,
    pub gate: String,
    pub exit_code: i32,
    pub expected_revision: i64,
    pub source_revision: String,
    pub source_tree_sha256: String,
    #[serde(default)]
    pub build_identity: String,
    pub gate_script_sha256: String,
    pub stdout_sha256: String,
    pub stderr_sha256: String,
    pub started_at: String,
    pub completed_at: String,
    pub runtime_proof: Vec<RuntimeLaneProof>,
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn validate_shadow(shadow: &ShadowResult) -> Result<()> {
    let mut unsigned = shadow.clone();
    unsigned.shadow_sha256.clear();
    if shadow.status != "pass"
        || shadow.decision != "release"
        || !shadow.access_verified
        || !shadow.mismatch_dimensions.is_empty()
        || shadow.expected_projection != shadow.actual_projection
        || shadow.review_pass_id.is_empty()
        || shadow.admission_revision < 0
        || !digest(&shadow.shadow_sha256)
        || sha256_hex(&serde_json::to_vec(&unsigned)?) != shadow.shadow_sha256
    {
        return Err(AdmissionError::InvalidProof.into());
    }
    Ok(())
}

impl RuntimeLaneProof {
    /// Enrollment requires current aggregator state. Historical receipt integrity
    /// can still be checked independently through validate().
    pub fn supports_current_obligations(&self) -> bool {
        self.shadow_result.has_current_obligation_roles()
            && self
                .shadow_results
                .iter()
                .all(ShadowResult::has_current_obligation_roles)
    }

    pub fn validate(&self) -> Result<()> {
        validate_shadow(&self.shadow_result)?;
        if self.schema_version != "review_context_gate_runtime_v1"
            || !matches!(self.transport.as_str(), "files" | "versioned_api")
            || self.status != "pass"
            || self.decision != "release"
            || self.ordinary_input_count != 7
            || self.split_input_count != 8
            || !self.initial_normalizer
            || self.scope_count == 0
            || self.scope_count > 1024
            || self.source_restored != (self.transport == "versioned_api")
            || self.shadow_results.is_empty()
            || self.shadow_results.len() > 64
            || self.run_id != self.shadow_result.run_id
            || self.review_pass_id != self.shadow_result.review_pass_id
            || self.shadow_id != self.shadow_result.shadow_id
            || self.shadow_sha256 != self.shadow_result.shadow_sha256
            || self.admission_revision != self.shadow_result.admission_revision
            || !self.shadow_results.contains(&self.shadow_result)
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        let expected: Vec<SourceReference> =
            serde_json::from_value(self.shadow_result.expected_projection["sources"].clone())
                .map_err(|_| AdmissionError::InvalidProof)?;
        if expected != self.source_refs
            || self.source_refs.len() < 7
            || self.source_refs.len() > 1024
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        for source in &self.source_refs {
            source
                .validate()
                .map_err(|_| AdmissionError::InvalidProof)?;
            if source.run_id != self.run_id {
                return Err(AdmissionError::InvalidProof.into());
            }
        }
        for shadow in &self.shadow_results {
            validate_shadow(shadow)?;
            if shadow.run_id != self.run_id {
                return Err(AdmissionError::InvalidProof.into());
            }
        }
        Ok(())
    }
}

impl GateAttestation {
    fn has_current_lane(&self) -> bool {
        matches!(self.runtime_proof.as_slice(), [lane] if lane.transport == "versioned_api")
    }

    /// Receipts accepted while workflows could still keep results in files carry
    /// two lanes. They stay readable, but they cannot enable this build.
    fn has_retired_file_lane(&self) -> bool {
        matches!(self.runtime_proof.as_slice(), [files, api]
            if files.transport == "files" && api.transport == "versioned_api")
    }

    pub(super) fn verify_deployment(&self) -> Result<()> {
        if !self.has_current_lane() {
            return Err(AdmissionError::InvalidProof.into());
        }
        let candidate = self
            .gate_daemon_build
            .as_ref()
            .ok_or(AdmissionError::InvalidProof)?;
        if !self
            .runtime_proof
            .iter()
            .all(RuntimeLaneProof::supports_current_obligations)
            || !candidate.matches_current_compilation()
            || !candidate.matches_linked_program()?
            || self.build_identity != super::executing_build_identity()?
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != "review_context_gate_attestation_v1"
            || self.contract_version != super::CONTRACT_VERSION
            || self.cutover_policy_revision != super::CUTOVER_POLICY_REVISION
            || self.gate != "review-context"
            || self.exit_code != 0
            || (!self.build_identity.is_empty() && !digest(&self.build_identity))
            || self.expected_revision < 0
            || self.expected_revision == i64::MAX
            || !(self.has_current_lane() || self.has_retired_file_lane())
            || ![40, 64].contains(&self.source_revision.len())
            || !self
                .source_revision
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || [
                &self.source_tree_sha256,
                &self.gate_script_sha256,
                &self.stdout_sha256,
                &self.stderr_sha256,
            ]
            .iter()
            .any(|hash| !digest(hash))
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        let start = chrono::DateTime::parse_from_rfc3339(&self.started_at)
            .map_err(|_| AdmissionError::InvalidProof)?;
        let end = chrono::DateTime::parse_from_rfc3339(&self.completed_at)
            .map_err(|_| AdmissionError::InvalidProof)?;
        if end < start
            || (end - start).num_seconds() > 3600
            || serde_json::to_vec(self)?.len() > 4 * 1024 * 1024
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        if let Some(candidate) = &self.gate_daemon_build {
            if !digest(&self.build_identity)
                || self.source_tree_sha256 != candidate.source_tree_sha256
            {
                return Err(AdmissionError::InvalidProof.into());
            }
            candidate.verify_lanes(&self.runtime_proof)?;
        }
        for lane in &self.runtime_proof {
            lane.validate()?;
        }
        Ok(())
    }
}

pub async fn attest_and_enable(
    pool: &PgPool,
    expected_revision: i64,
    receipt: &GateAttestation,
) -> Result<AdmissionState> {
    receipt.validate()?;
    receipt.verify_deployment()?;
    if receipt.expected_revision != expected_revision {
        return Err(AdmissionError::InvalidProof.into());
    }
    let body = serde_json::to_string(receipt)?;
    let hash = sha256_hex(body.as_bytes());
    let mut tx =
        begin_repository_transaction(pool, "review_context_admission.attest_and_enable").await?;
    let state = readback_conn(&mut tx).await?;
    if state.revision != expected_revision {
        return Err(AdmissionError::RevisionConflict.into());
    }
    let reference = GateAttestationReference {
        attestation_id: uuid::Uuid::new_v4().to_string(),
        receipt_sha256: hash.clone(),
        accepted_revision: expected_revision + 1,
    };
    sqlx::query("INSERT INTO review_context_gate_attestations(attestation_id,receipt_sha256,receipt_json,expected_revision,accepted_revision) VALUES($1,$2,$3,$4,$5)")
        .bind(&reference.attestation_id).bind(hash).bind(body).bind(expected_revision).bind(reference.accepted_revision).execute(&mut **tx).await?;
    sqlx::query("UPDATE review_context_admission SET revision=revision+1,enabled=1,reason='gate_attested',proof_json=NULL,gate_attestation_json=$1 WHERE singleton=1 AND revision=$2")
        .bind(serde_json::to_string(&reference)?).bind(expected_revision).execute(&mut **tx).await?;
    let result = readback_conn(&mut tx).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn read_gate_attestation(
    pool: &PgPool,
    reference: &GateAttestationReference,
) -> Result<GateAttestation> {
    verify_gate_attestation_tx(
        &mut *pool.acquire().await?,
        reference,
        reference.accepted_revision,
    )
    .await
}

pub(super) async fn verify_gate_attestation_tx(
    conn: &mut PgConnection,
    reference: &GateAttestationReference,
    current_revision: i64,
) -> Result<GateAttestation> {
    let row:Option<(String,String,i64,i64)>=sqlx::query_as("SELECT receipt_json,receipt_sha256,expected_revision,accepted_revision FROM review_context_gate_attestations WHERE attestation_id=$1")
        .bind(&reference.attestation_id).fetch_optional(conn).await?;
    let (body, hash, expected, accepted) = row.ok_or(AdmissionError::InvalidProof)?;
    if hash != reference.receipt_sha256
        || sha256_hex(body.as_bytes()) != hash
        || accepted != reference.accepted_revision
        || accepted != expected + 1
        || current_revision < accepted
    {
        return Err(AdmissionError::InvalidProof.into());
    }
    let receipt: GateAttestation =
        serde_json::from_str(&body).map_err(|_| AdmissionError::InvalidProof)?;
    receipt.validate()?;
    if receipt.expected_revision != expected {
        return Err(AdmissionError::InvalidProof.into());
    }
    Ok(receipt)
}
