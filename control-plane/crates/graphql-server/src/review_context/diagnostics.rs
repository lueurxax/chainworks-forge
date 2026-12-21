//! Run/stage diagnostics are another delivery surface for copied evidence.
//! An unavailable source redacts diagnostic payloads, not public status events.
use anyhow::Result;
use db::repos::review_source_access::{
    self,
    ideas::diagnostics::{DiagnosticAdmission, DiagnosticBatch, DiagnosticRead},
    AccessError, SourceProvenance,
};
use domain::{
    ids::{IdeaId, RunId},
    review_context::SourceReference,
};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::types::{run::GqlRun, stage::GqlStageExecution};

// Existing public status/summary surfaces do not require a configured scope,
// but an explicit restriction always applies, including legacy runs.
pub(super) fn require_public_run_scope(principal: &auth::Principal, run: RunId) -> Result<()> {
    if principal
        .run_scope
        .as_ref()
        .is_some_and(|scope| !scope.contains(&run.to_string()))
    {
        return Err(AccessError::NotFound.into());
    }
    Ok(())
}

pub async fn can_project_run_diagnostics(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
) -> Result<()> {
    authorize_diagnostics(pool, run, principal, &[], false).await
}

async fn authorize_diagnostics(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
    values: &[Value],
    malformed: bool,
) -> Result<()> {
    require_public_run_scope(principal, run)?;
    let permits = |origin| auth::review_context::require_run(principal, origin).is_ok();
    let read =
        DiagnosticRead::capture(&mut *pool.acquire().await?, run, &principal.id, &permits).await?;
    authorize_captured_diagnostics(pool, run, principal, read, values, malformed).await
}

async fn authorize_captured_diagnostics(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
    read: DiagnosticRead,
    values: &[Value],
    malformed: bool,
) -> Result<()> {
    let permits = |origin| auth::review_context::require_run(principal, origin).is_ok();
    if read.legacy() {
        return read.admit(pool, &[], permits).await;
    }
    if malformed {
        return Err(AccessError::NotFound.into());
    }
    let mut sources = std::collections::HashSet::<SourceProvenance>::new();
    let rows:Vec<(String,i64,String)>=sqlx::query_as("SELECT name,generation,sha256 FROM workflow_output_versions v WHERE run_id=$1 AND generation=(SELECT MAX(generation) FROM workflow_output_versions n WHERE n.run_id=v.run_id AND n.name=v.name) ORDER BY name")
        .bind(run.to_string()).fetch_all(pool).await?;
    for (name, generation, hash) in rows {
        sources.insert(
            SourceReference {
                run_id: run,
                name,
                producing_generation: generation,
                source_sha256: hash,
            }
            .into(),
        );
    }
    for artifact in db::repos::artifacts::list_by_run(pool, run).await? {
        let authorization = super::authorize_artifact(
            pool,
            run,
            &artifact.id.to_string(),
            &artifact.name,
            &artifact.file_path,
            artifact.checksum_sha256.as_deref(),
            principal,
        )
        .await?;
        for source in authorization.receipt.sources {
            sources.insert(source);
        }
    }
    let mut pending: Vec<&Value> = values.iter().collect();
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(object) => {
                if let (Some(generation), Some(hash)) = (
                    object.get("producing_generation").and_then(Value::as_i64),
                    object.get("source_sha256").and_then(Value::as_str),
                ) {
                    let source_run = object
                        .get("run_id")
                        .map(|id| serde_json::from_value(id.clone()))
                        .transpose()?
                        .unwrap_or(run);
                    if source_run != run {
                        return Err(AccessError::NotFound.into());
                    }
                    let names = if let Some(name) = object.get("name").and_then(Value::as_str) {
                        vec![name.to_owned()]
                    } else {
                        sqlx::query_scalar("SELECT name FROM workflow_output_versions WHERE run_id=$1 AND generation=$2 AND sha256=$3 ORDER BY name")
                            .bind(run.to_string()).bind(generation).bind(hash).fetch_all(pool).await?
                    };
                    if names.is_empty() {
                        return Err(AccessError::NotFound.into());
                    }
                    for name in names {
                        let source = SourceReference {
                            run_id: run,
                            name,
                            producing_generation: generation,
                            source_sha256: hash.into(),
                        };
                        source.validate().map_err(|_| AccessError::NotFound)?;
                        let source = source.into();
                        sources.insert(source);
                    }
                }
                if let (Some(generation), Some(hash)) = (
                    object
                        .get("selection_manifest_generation")
                        .and_then(Value::as_i64),
                    object
                        .get("selection_manifest_sha256")
                        .and_then(Value::as_str),
                ) {
                    let source = SourceReference {
                        run_id: run,
                        name: "review_corpus_bundle_v2".into(),
                        producing_generation: generation,
                        source_sha256: hash.into(),
                    }
                    .into();
                    sources.insert(source);
                }
                pending.extend(object.values());
            }
            Value::Array(values) => pending.extend(values),
            Value::String(uri)
                if uri.starts_with("chainworks://runs/") && uri.contains("/workflow-outputs/") =>
            {
                let source = review_source_access::workflow_reference_for_uri(pool, run, uri)
                    .await?
                    .into();
                sources.insert(source);
            }
            _ => {}
        }
    }
    // Every distinct identity must exist in the run. The shared graph
    // walker enforces that durable cardinality for principal readback.
    let sources: Vec<_> = sources.into_iter().collect();
    read.admit(pool, &sources, permits).await
}

fn diagnostic_values<'a>(fields: impl IntoIterator<Item = Option<&'a str>>) -> (Vec<Value>, bool) {
    let mut values = Vec::new();
    let mut malformed = false;
    for field in fields.into_iter().flatten() {
        if field.len() > 1024 * 1024 {
            malformed = true;
            continue;
        }
        match serde_json::from_str(field) {
            Ok(value) => values.push(value),
            Err(_) => malformed = true,
        }
    }
    (values, malformed)
}

pub async fn protect_stage_json(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
    stage: &mut Value,
) -> Result<()> {
    require_public_run_scope(principal, run)?;
    let (values, malformed) = diagnostic_values([
        stage["validation_failure_json"].as_str(),
        stage["evidence_packet_json"].as_str(),
        stage["recovery_snapshot_json"].as_str(),
    ]);
    if authorize_diagnostics(pool, run, principal, &values, malformed)
        .await
        .is_ok()
    {
        return Ok(());
    }
    let generation = values.iter().find_map(|value| {
        value
            .get("accepted_review_generation")
            .and_then(Value::as_i64)
    });
    if stage["validation_failure_json"].is_string() {
        stage["validation_failure_json"]=json!(json!({"schema_version":"review_context_redacted_v1","reason_code":"source_not_found","accepted_review_generation":generation,"attempt_number":stage["attempt_number"]}).to_string());
    }
    stage["evidence_packet_json"] = Value::Null;
    stage["recovery_snapshot_json"] = Value::Null;
    if stage["terminal_reason"].is_string() {
        stage["terminal_reason"] = json!("source_not_found");
    }
    // Canonical run resources can attach execution envelopes after loading the
    // stage. They cannot carry raw copied context around the redacted packet.
    if let Some(executions) = stage["agent_executions"].as_array_mut() {
        for execution in executions {
            if let Some(object) = execution.as_object_mut() {
                object.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "id" | "agent_id"
                            | "stage_execution_id"
                            | "provider"
                            | "model"
                            | "status"
                            | "started_at"
                            | "completed_at"
                    )
                });
            }
        }
    }
    Ok(())
}

pub async fn protect_gql_stage(
    pool: &PgPool,
    principal: &auth::Principal,
    stage: &mut GqlStageExecution,
) -> Result<()> {
    let run: RunId = stage
        .run_id
        .as_str()
        .parse()
        .map_err(|_| AccessError::NotFound)?;
    let mut value = json!({"attempt_number":stage.attempt_number,"validation_failure_json":stage.validation_failure_json,"evidence_packet_json":stage.evidence_packet_json,"recovery_snapshot_json":stage.recovery_snapshot_json,"terminal_reason":stage.terminal_reason});
    protect_stage_json(pool, run, principal, &mut value).await?;
    stage.validation_failure_json = value["validation_failure_json"].as_str().map(str::to_owned);
    stage.evidence_packet_json = value["evidence_packet_json"].as_str().map(str::to_owned);
    stage.recovery_snapshot_json = value["recovery_snapshot_json"].as_str().map(str::to_owned);
    stage.terminal_reason = value["terminal_reason"].as_str().map(str::to_owned);
    Ok(())
}

pub async fn protect_gql_run(
    pool: &PgPool,
    principal: &auth::Principal,
    run: &mut GqlRun,
) -> Result<()> {
    let id: RunId = run.id.as_str().parse().map_err(|_| AccessError::NotFound)?;
    require_public_run_scope(principal, id)?;
    let (mut values, malformed) = diagnostic_values([
        run.active_artifact_index_json.as_deref(),
        run.run_state_projection_json.as_deref(),
        run.operator_overrides_json.as_deref(),
        run.delivery_configuration_json.as_deref(),
        run.review_routing_json.as_deref(),
        run.delivery_preflight_json.as_deref(),
        run.drift_details_json.as_deref(),
        run.legacy_discovery_overrides_json.as_deref(),
    ]);
    for value in [
        run.implementation_handoff_status_json.as_ref(),
        run.main_sync_readback_json.as_ref(),
        run.knowledge_capsule_readback_json.as_ref(),
        run.rollout_contract_readback_json.as_ref(),
        run.side_effect_readback_json.as_ref(),
        run.retry_authority_json.as_ref(),
        run.retry_authority_history_json.as_ref(),
        run.p091_orphan_repair_readback_json.as_ref(),
        run.closeout_readiness_summary_json.as_ref(),
        run.implementation_closeout_readiness_summary.as_ref(),
        run.p094_boundary_readback_json.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        values.push(value.0.clone());
    }
    if authorize_diagnostics(pool, id, principal, &values, malformed)
        .await
        .is_ok()
    {
        return Ok(());
    }
    if super::can_project_idea_seed(pool, id, principal)
        .await
        .is_err()
    {
        run.project_key = None;
    }
    run.active_artifact_index_json = None;
    run.run_state_projection_json = None;
    run.operator_overrides_json = None;
    run.delivery_configuration_json = None;
    run.review_routing_json = None;
    run.delivery_preflight_json = None;
    run.drift_details_json = None;
    run.workflow_conflict = None;
    run.implementation_handoff_status_json = None;
    run.legacy_discovery_overrides_json = None;
    run.implementation_self_assessment_summary = None;
    run.main_sync_readback_json = None;
    run.knowledge_capsule_readback_json = None;
    run.rollout_contract_readback_json = None;
    run.side_effect_readback_json = None;
    run.code_writer_completion_receipts.clear();
    run.retry_authority_json = None;
    run.retry_authority_history_json = None;
    run.p091_orphan_repair_readback_json = None;
    run.closeout_readiness_summary_json = None;
    run.implementation_closeout_readiness_summary = None;
    run.p094_boundary_readback_json = None;
    run.p083_rollout_contract_readback = None;
    Ok(())
}

pub async fn protect_run_json(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
    value: &mut Value,
) -> Result<()> {
    require_public_run_scope(principal, run)?;
    let (extra, malformed) = run_diagnostic_values(value);
    if authorize_diagnostics(pool, run, principal, &extra, malformed)
        .await
        .is_ok()
    {
        return Ok(());
    }
    redact_run_json(pool, run, principal, value).await
}

/// Batch the individual audit receipts of proven legacy projections. Protected
/// rows keep the same captured-source authorization and redaction as detail.
pub async fn protect_run_list_page(
    pool: &PgPool,
    principal: &auth::Principal,
    page: &mut [(RunId, IdeaId, Value)],
    only_page_in_flight: bool,
) -> Result<()> {
    let mut targets = Vec::with_capacity(page.len());
    for (run, idea, _) in page.iter() {
        require_public_run_scope(principal, *run)?;
        targets.push((*run, *idea));
    }
    let permits = |origin| auth::review_context::require_run(principal, origin).is_ok();
    let admissions = match DiagnosticBatch::capture(pool, &targets, &principal.id, &permits).await {
        Ok(batch) => batch.admit_unprotected(pool).await,
        Err(_) => (0..page.len())
            .map(|_| DiagnosticAdmission::Denied)
            .collect(),
    };
    anyhow::ensure!(admissions.len() == page.len(), AccessError::StaleAuthorization);
    // Keep at most six independent policy transactions in flight per request.
    // Two pages can overlap. A scoped request still releases in order. Await
    // every started decision, including failures, before returning the page.
    let width = if principal.run_scope.is_some() {
        1
    } else if only_page_in_flight {
        6
    } else {
        3
    };
    let mut rows = page.iter_mut().zip(admissions);
    loop {
        let batch: Vec<_> = rows.by_ref().take(width)
            .map(|(row, decision)| protect_run_list_row(pool, principal, row, decision))
            .collect();
        if batch.is_empty() {
            break;
        }
        for decision in futures_util::future::join_all(batch).await {
            decision?;
        }
    }
    Ok(())
}

async fn protect_run_list_row(
    pool: &PgPool,
    principal: &auth::Principal,
    (run, _, value): &mut (RunId, IdeaId, Value),
    admission: DiagnosticAdmission,
) -> Result<()> {
    let allowed = match admission {
        DiagnosticAdmission::Released => true,
        DiagnosticAdmission::Check(read) if read.legacy() => {
            read.admit(pool, &[], |origin| auth::review_context::require_run(principal, origin).is_ok())
                .await
                .is_ok()
        }
        DiagnosticAdmission::Check(read) => {
            let (extra, malformed) = run_diagnostic_values(value);
            authorize_captured_diagnostics(pool, *run, principal, read, &extra, malformed)
                .await
                .is_ok()
        }
        DiagnosticAdmission::Denied => false,
    };
    if !allowed {
        redact_run_json(pool, *run, principal, value).await?;
    }
    Ok(())
}

fn run_diagnostic_values(value: &Value) -> (Vec<Value>, bool) {
    let mut extra = vec![value.clone()];
    let mut malformed = false;
    if let Some(object) = value.as_object() {
        for (key, field) in object {
            if key.ends_with("_json") {
                if let Some(text) = field.as_str() {
                    let (values, bad) = diagnostic_values([Some(text)]);
                    extra.extend(values);
                    malformed |= bad;
                }
            }
        }
    }
    (extra, malformed)
}

async fn redact_run_json(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
    value: &mut Value,
) -> Result<()> {
    if super::can_project_idea_seed(pool, run, principal)
        .await
        .is_err()
    {
        if let Some(object) = value.as_object_mut() {
            object.remove("project_key");
        }
    }
    if let Some(stages) = value.get_mut("stages").and_then(Value::as_array_mut) {
        for stage in stages {
            protect_stage_json(pool, run, principal, stage).await?;
        }
    }
    if let Some(object) = value.as_object_mut() {
        object.retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "run_id"
                    | "idea_id"
                    | "status"
                    | "workflow_id"
                    | "workflow_title"
                    | "workflow_family"
                    | "project_key"
                    | "risk_class"
                    | "stack"
                    | "started_at"
                    | "completed_at"
                    | "cancellation_requested_at"
                    | "cancellation_settled_at"
                    | "total_stages"
                    | "completed_stages"
                    | "failed_stages"
                    | "pending_approvals"
                    | "active_stage_label"
                    | "active_stage_id"
                    | "projection_present"
                    | "projection_lag"
                    | "freshness_state"
                    | "stages"
            )
        });
        object.insert("diagnostics_reason_code".into(), json!("source_not_found"));
    }
    Ok(())
}
