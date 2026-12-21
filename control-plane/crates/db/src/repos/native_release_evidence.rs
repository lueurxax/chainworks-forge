//! Integrity checks shared by native release settlement and public source authorization.
use super::workflow_outputs;
use anyhow::{ensure, Context, Result};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::side_effect::{EffectKind, SideEffect, SideEffectId};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "forge_release_effect_v1";

#[derive(Serialize, Deserialize)]
pub struct Evidence {
    pub schema_version: String,
    pub run_id: RunId,
    pub stage_execution_id: StageExecutionId,
    pub agent_execution_id: AgentExecutionId,
    pub effect_id: SideEffectId,
    pub effect_kind: EffectKind,
    pub fingerprint: String,
    pub output_name: String,
    pub content: String,
    pub sha256: String,
    /// The first effect of each two-step release is private until its pair is accepted.
    pub accepted_generation: Option<i64>,
}

impl Evidence {
    pub fn metadata(&self) -> serde_json::Value {
        let receipt = self;
        let resource = receipt.accepted_generation.map(|generation| {
            format!(
                "chainworks://runs/{}/workflow-outputs/{generation}/{}",
                receipt.run_id, receipt.output_name
            )
        });
        serde_json::json!({
            "effect_id": receipt.effect_id,
            "stage_execution_id": receipt.stage_execution_id,
            "agent_execution_id": receipt.agent_execution_id,
            "output_name": receipt.output_name,
            "sha256": receipt.sha256,
            "generation": receipt.accepted_generation,
            "resource": resource,
        })
    }
}

/// Execution binding used by both publication ledgers. Each reader must
/// additionally check the exact accepted generation and producing actor.
#[derive(Deserialize)]
pub(super) struct EffectIdentity {
    pub(super) id: SideEffectId,
    pub(super) run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: Option<AgentExecutionId>,
    pub(super) effect_kind: EffectKind,
    request_fingerprint: String,
    pub(super) expected_evidence_json: Option<String>,
    observed_evidence_summary_json: Option<String>,
}

pub(super) fn decode_effect(effect: &EffectIdentity) -> Result<Evidence> {
    let raw = effect
        .observed_evidence_summary_json
        .as_deref()
        .context("missing native release evidence")?;
    let e: Evidence = serde_json::from_str(raw).context("decode native release evidence")?;
    let output_name = match effect.effect_kind {
        EffectKind::GitCommit => "release_manifest",
        EffectKind::GitPush => "git_push_receipt",
        EffectKind::BuildArchive => "release_bundle_manifest",
        EffectKind::ConnectUpload => "connect_upload_receipt",
        _ => anyhow::bail!("unexpected native release effect"),
    };
    ensure!(
        e.schema_version == SCHEMA
            && e.run_id == effect.run_id
            && e.stage_execution_id == effect.stage_execution_id
            && Some(e.agent_execution_id) == effect.agent_execution_id
            && e.effect_id == effect.id
            && e.effect_kind == effect.effect_kind
            && e.fingerprint == effect.request_fingerprint
            && e.output_name == output_name
            && crate::evidence_spool::sha256_hex(e.content.as_bytes()) == e.sha256,
        "native release evidence failed integrity or execution binding"
    );
    ensure!(
        e.accepted_generation.is_some()
            == matches!(
                effect.effect_kind,
                EffectKind::GitPush | EffectKind::ConnectUpload
            ),
        "missing or unexpected release publication"
    );
    Ok(e)
}

pub async fn verified_conn(
    conn: &mut sqlx::PgConnection,
    effect: &SideEffect,
) -> Result<Evidence> {
    let e = decode_effect(&EffectIdentity {
        id: effect.id.clone(),
        run_id: effect.run_id,
        stage_execution_id: effect.stage_execution_id,
        agent_execution_id: effect.agent_execution_id,
        effect_kind: effect.effect_kind.clone(),
        request_fingerprint: effect.request_fingerprint.clone(),
        expected_evidence_json: effect.expected_evidence_json.clone(),
        observed_evidence_summary_json: effect.observed_evidence_summary_json.clone(),
    })?;
    if let Some(generation) = e.accepted_generation {
        let record =
            workflow_outputs::read_at_conn(conn, effect.run_id, &e.output_name, generation)
                .await?
                .context("accepted release output missing")?;
        ensure!(
            record.generation == generation
                && record.sha256 == e.sha256
                && record.stage_execution_id == e.stage_execution_id.to_string()
                && record.agent_execution_id == Some(e.agent_execution_id.to_string()),
            "accepted output differs from native release evidence"
        );
    }
    Ok(e)
}
