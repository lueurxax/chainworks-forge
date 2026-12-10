//! The execution boundary for a workflow whose frozen plan selects Forge records.
use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use db::repos::workflow_outputs::{self, CommitOutputs, OutputVersion};
use domain::ids::{AgentExecutionId, RunId};
use sqlx::SqlitePool;

use crate::contracts::{CapturedOutput, DeclaredOutput};

#[derive(Clone)]
pub(crate) struct ReadSnapshot {
    run: RunId,
    pub generation: i64,
    files: Option<crate::workflow_bundle::PinnedFileBundle>,
}

tokio::task_local! {
    static READ_SNAPSHOT: ReadSnapshot;
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static PAUSE_AFTER_COHORT_READ: (
        &'static str, std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>
    );
    pub(crate) static COHORT_READ_TRACE: std::sync::Arc<std::sync::Mutex<Vec<acp::input_context::WorkflowInput>>>;
}

impl ReadSnapshot {
    pub(crate) async fn pin_latest(pool: &SqlitePool, run: RunId) -> Result<Self> {
        Self::at(pool, run, workflow_outputs::current_generation(pool, run).await?).await
    }

    pub(crate) async fn at(pool: &SqlitePool, run: RunId, generation: i64) -> Result<Self> {
        let files = crate::workflow_bundle::pin_runtime_at(pool, run, generation).await?;
        Ok(Self { run, generation, files })
    }

    pub(crate) fn active(run: RunId) -> Option<Self> {
        READ_SNAPSHOT.try_with(|snapshot| (snapshot.run == run).then(|| snapshot.clone())).ok().flatten()
    }

    pub(crate) async fn scope<T>(self, operation: impl std::future::Future<Output = T>) -> T {
        READ_SNAPSHOT.scope(self, operation).await
    }

    pub(crate) async fn read(&self, pool: &SqlitePool, name: &str) -> Result<Option<OutputVersion>> {
        let value = match &self.files {
            Some(files) if crate::workflow_bundle::NAMES.contains(&name) => {
                let record = workflow_outputs::read_at_metadata(pool, self.run, name, self.generation)
                    .await?
                    .context("p114_file_catalog_and_index_diverge")?;
                Ok(Some(crate::workflow_bundle::record_from_pin(record, files)?))
            }
            _ => workflow_outputs::read_at(pool, self.run, name, self.generation).await,
        };
        #[cfg(test)]
        {
            if let Ok(Some(record)) = &value {
                let _ = COHORT_READ_TRACE.try_with(|trace| trace.lock().unwrap().push(
                    acp::input_context::WorkflowInput {
                        name: record.name.clone(), generation: record.generation,
                        sha256: record.sha256.clone(), content: record.content.clone(),
                    },
                ));
            }
            if let Ok(Some((read, done))) = PAUSE_AFTER_COHORT_READ.try_with(|(watched,read,done)| {
                (name == *watched).then(|| (read.clone(),done.clone()))
            }) {
                read.notify_one();
                done.notified().await;
            }
        }
        value
    }
}

pub(crate) async fn latest(
    pool: &SqlitePool,
    run: RunId,
    name: &str,
) -> Result<Option<OutputVersion>> {
    let snapshot = match ReadSnapshot::active(run) {
        Some(snapshot) => snapshot,
        None => ReadSnapshot::pin_latest(pool, run).await?,
    };
    snapshot.read(pool, name).await
}

/// Read an explicitly bound generation, as used for durable review source
/// comparison or a previously presented approval.
pub(crate) async fn pinned_record(
    pool: &SqlitePool,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<Option<OutputVersion>> {
    ReadSnapshot::at(pool, run, generation).await?.read(pool, name).await
}

pub(crate) async fn freeze_approved_proposal(
    pool: &SqlitePool,
    run: &domain::run::Run,
    stage: &domain::stage::StageExecution,
    gates: &[&str],
) -> Result<Option<domain::artifact::Artifact>> {
    let decision: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT a.id,v.generation,COALESCE(v.observed_generation,v.generation)
         FROM approvals a JOIN workflow_approval_versions v ON v.approval_id=a.id
         WHERE a.run_id=? AND a.decision='granted' AND a.stage_id IN (SELECT value FROM json_each(?))
         ORDER BY a.decided_at DESC,a.rowid DESC LIMIT 1"
    ).bind(run.id.to_string()).bind(serde_json::to_string(&gates)?).fetch_optional(pool).await?;
    let Some((approval, pinned, observed)) = decision else {
        return Ok(None);
    };
    let key = format!("approval:{approval}:freeze");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT a.id FROM workflow_output_generations g JOIN artifacts a ON a.run_id=g.run_id
         AND a.file_path GLOB 'chainworks://*/workflow-outputs/*'
         AND a.file_path='chainworks://runs/'||g.run_id||'/workflow-outputs/'||g.generation||'/approved_proposal'
         WHERE g.run_id=? AND g.idempotency_key=?",
    ).bind(run.id.to_string()).bind(&key).fetch_optional(pool).await?;
    if let Some(id) = existing {
        return db::repos::artifacts::find_by_id(pool, id.parse()?).await;
    }
    let source = pinned_record(pool, run.id, "proposal_current", pinned)
        .await?
        .context("presented proposal version unavailable")?;
    let proposal_path = std::path::Path::new("proposal_current");
    let data = source.content.as_bytes();
    let failures =
        crate::rollout_contract_preflight::approved_proposal_rollout_contract_lint_failures(
            data,
            proposal_path,
            &run.workspace_root,
        )?;
    if !failures.is_empty() {
        return Ok(None);
    }
    let bytes = data.len() as i64;
    let outputs = BTreeMap::from([("approved_proposal".into(), source.content)]);
    let stage_id = stage.id.to_string();
    let req = CommitOutputs {
        run_id: run.id,
        stage_execution_id: &stage_id,
        agent_execution_id: None,
        expected_generation: observed,
        idempotency_key: &key,
        inputs: &[],
        outputs: &outputs,
    };
    let prepared = workflow_outputs::prepare(pool, &req).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    let uri = format!(
        "chainworks://runs/{}/workflow-outputs/{generation}/approved_proposal",
        run.id
    );
    if let Some((existing,)) = sqlx::query_as::<_, (String,)>(
        "SELECT id FROM artifacts WHERE run_id=? AND file_path=?
         AND file_path GLOB 'chainworks://*/workflow-outputs/*' LIMIT 1",
    )
    .bind(run.id.to_string())
    .bind(&uri)
    .fetch_optional(&mut **tx)
    .await?
    {
        tx.commit().await?;
        return db::repos::artifacts::find_by_id(pool, existing.parse()?).await;
    }
    let artifact = domain::artifact::Artifact {
        id: domain::ids::ArtifactId::new(),
        run_id: run.id,
        stage_id: stage.stage_id.clone(),
        agent_id: "system".into(),
        name: "approved_proposal".into(),
        contract_id: "approved_proposal".into(),
        format: domain::artifact::ArtifactFormat::Json,
        file_path: uri,
        checksum_sha256: Some(source.sha256),
        size_bytes: Some(bytes),
        provider: "control_plane".into(),
        model: None,
        created_at: chrono::Utc::now(),
        is_pinned: true,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert_tx(&mut tx, &artifact).await?;
    tx.commit().await?;
    Ok(Some(artifact))
}

/// Replaying one claimed invocation must address the same input snapshot. A new
/// stage attempt receives a fresh binding, even when its payload came from retry.
pub(crate) async fn pin(
    pool: &SqlitePool,
    run: RunId,
    item: &str,
    execution: AgentExecutionId,
) -> Result<i64> {
    let generation = workflow_outputs::current_generation(pool, run).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.pin").await?;
    let bound = sqlx::query_scalar(
        "UPDATE work_items SET payload_json=json_set(payload_json,
          '$.workflow_data_plane','forge_api_v1',
          '$.workflow_output_generation', CASE WHEN json_extract(payload_json,'$.workflow_output_execution')=?1
              THEN json_extract(payload_json,'$.workflow_output_generation')
              ELSE COALESCE(json_extract(payload_json,'$.p060_input_generation'),
                  json_extract(payload_json,'$.p113_input_generation'), ?2) END,
          '$.workflow_output_execution',?1)
         WHERE id=?3 AND run_id=?4 AND status='running'
           AND (json_type(payload_json,'$.p113_input_generation') IS NULL OR (
             json_type(payload_json,'$.p113_input_generation')='integer'
             AND json_extract(payload_json,'$.p113_input_generation') BETWEEN 1 AND ?2
             AND json_extract(payload_json,'$.p113_review_context.accepted_generation')=json_extract(payload_json,'$.p113_input_generation')
             AND json_extract(payload_json,'$.p113_review_context.stage_execution_id')=json_extract(payload_json,'$.stage_execution_id')
             AND json_extract(payload_json,'$.p113_review_context.run_id')=?4
             AND EXISTS (SELECT 1 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id
                WHERE a.id=?1 AND a.status='running' AND s.run_id=?4
                  AND s.id=json_extract(payload_json,'$.stage_execution_id')
                  AND a.id=json_extract(payload_json,'$.p058_claimed.agent_execution_id'))))
           AND (
           (json_type(payload_json,'$.p060_input_generation') IS NULL AND json_type(payload_json,'$.p060_input_record') IS NULL)
           OR (json_type(payload_json,'$.p060_input_generation')='integer' AND EXISTS (
             SELECT 1 FROM workflow_output_generations g JOIN workflow_output_versions v
               ON v.run_id=g.run_id AND v.generation=g.generation
             JOIN agent_executions a ON a.id=?1 AND a.stage_execution_id=g.stage_execution_id AND a.status='running'
             WHERE g.run_id=?4 AND g.agent_execution_id IS NULL
               AND a.id=json_extract(payload_json,'$.p058_claimed.agent_execution_id')
               AND g.stage_execution_id=json_extract(payload_json,'$.stage_execution_id')
               AND g.generation=json_extract(payload_json,'$.p060_input_generation')
               AND v.name=json_extract(payload_json,'$.p060_input_record')
               AND v.name IN ('agent_selection_plan_v1','review_corpus_bundle_v2'))))
         RETURNING json_extract(payload_json,'$.workflow_output_generation')"
    ).bind(execution.to_string()).bind(generation).bind(item).bind(run.to_string())
        .fetch_one(&mut **tx).await.context("bind accepted inputs to the running execution")?;
    tx.commit().await?;
    Ok(bound)
}

pub(crate) async fn inputs(
    pool: &SqlitePool,
    run: RunId,
    generation: i64,
    names: &[String],
    task: &str,
) -> Result<Vec<acp::input_context::WorkflowInput>> {
    let snapshot = ReadSnapshot::at(pool, run, generation).await?;
    let mut inputs = Vec::new();
    for name in names {
        // These two values are supplied by the initial Idea, outside the output store.
        if matches!(name.as_str(), "input.idea" | "input.file" | "idea" | "file") {
            continue;
        }
        let Some(record) = snapshot.read(pool, name).await? else {
            // These are observations of the previous review pass. The first routing has none.
            if task.starts_with("dynamic_review_")
                && matches!(
                    name.as_str(),
                    "proposal_feedback_coverage" | "reviewer_scope_plan" | "score_lift_backlog"
                )
            {
                continue;
            }
            anyhow::bail!("missing required Forge input {name} at generation {generation}");
        };
        inputs.push(acp::input_context::WorkflowInput {
            name: name.clone(),
            generation: record.generation,
            sha256: record.sha256,
            content: record.content,
        });
    }
    Ok(inputs)
}

pub(crate) async fn input_hashes(
    pool: &SqlitePool,
    run: RunId,
    generation: i64,
    names: &[String],
) -> Result<BTreeMap<String, String>> {
    let snapshot = ReadSnapshot::at(pool, run, generation).await?;
    let mut hashes = BTreeMap::new();
    for name in names {
        if let Some(record) = snapshot.read(pool, name).await? {
            hashes.insert(name.clone(), record.sha256);
        }
    }
    Ok(hashes)
}

pub(crate) async fn draft_basis(
    pool: &SqlitePool,
    run: RunId,
    stage: &str,
    execution: &str,
    generation: i64,
    names: &[String],
) -> Result<workflow_outputs::drafts::DraftBasis> {
    let backlog = workflow_outputs::read_at(pool, run, "score_lift_backlog", generation)
        .await?
        .context("missing pinned score_lift_backlog")?;
    let json: serde_json::Value = serde_json::from_str(&backlog.content)?;
    let pass = json
        .get("review_pass_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .context("missing review_pass_id")?;
    Ok(workflow_outputs::drafts::DraftBasis {
        run_id: run,
        source_stage_execution_id: stage.to_owned(),
        source_agent_execution_id: execution.to_owned(),
        task_name: "refine_proposal".to_owned(),
        review_pass_id: pass.to_owned(),
        input_generation: generation,
        input_hashes: input_hashes(pool, run, generation, names).await?,
    })
}

pub(crate) struct Candidate {
    pub key: String,
    pub outputs: BTreeMap<String, String>,
}

/// Only an interrupted read-only invocation of this exact work item can be
/// completed from a staged response. Manual retries have a new work-item ID.
pub(crate) async fn interrupted_submission(
    pool: &SqlitePool,
    run: RunId,
    stage: &str,
    item: &str,
    execution: &str,
    generation: i64,
) -> Result<Option<workflow_outputs::OutputSubmission>> {
    workflow_outputs::interrupted_submission(pool, run, stage, item, execution, generation).await
}

pub(crate) async fn current_submission(
    pool: &SqlitePool,
    run: RunId,
    stage: &str,
    item: &str,
    execution: &str,
    generation: i64,
) -> Result<Option<workflow_outputs::OutputSubmission>> {
    workflow_outputs::current_submission(pool, run, stage, item, execution, generation).await
}

pub(crate) async fn candidate(
    pool: &SqlitePool,
    run: RunId,
    stage: &str,
    execution: &str,
    generation: i64,
    inputs: &[String],
    declared: &[DeclaredOutput],
    envelope: &[acp::DiscoveredArtifact],
) -> Result<Candidate> {
    let mut outputs = BTreeMap::new();
    for part in envelope {
        ensure!(
            part.source_kind != acp::DiscoveredArtifactSourceKind::ExactPath
                && part.source_path.is_none(),
            "file output received by Forge record transport"
        );
        ensure!(
            declared.iter().any(|d| d.output_name == part.name
                || d.companion_output_name.as_ref() == Some(&part.name)),
            "undeclared Forge output {}",
            part.name
        );
        ensure!(
            part.content.len() <= 10 * 1024 * 1024,
            "Forge output exceeds transport limit"
        );
        let body = std::str::from_utf8(&part.content)?.to_owned();
        ensure!(
            outputs.insert(part.name.clone(), body).is_none(),
            "duplicate Forge output {}",
            part.name
        );
    }
    if let Some(submitted) = workflow_outputs::read_submission(pool, run, stage, execution).await? {
        ensure!(
            submitted.expected_generation == generation
                && (outputs.is_empty() || outputs == submitted.outputs),
            "Forge submission conflicts with the ACP reply or its bound inputs"
        );
        return Ok(Candidate {
            key: submitted.idempotency_key,
            outputs: submitted.outputs,
        });
    }
    let key = format!("acp:{execution}");
    if !outputs.is_empty() {
        workflow_outputs::submit(
            pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: stage,
                agent_execution_id: Some(execution),
                expected_generation: generation,
                idempotency_key: &key,
                inputs,
                outputs: &outputs,
            },
        )
        .await?;
    }
    Ok(Candidate { key, outputs })
}

pub(crate) fn captured(
    declared: &[DeclaredOutput],
    candidate: &Candidate,
) -> Result<Vec<CapturedOutput>> {
    for body in candidate.outputs.values() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
            ensure!(
                !matches!(
                    value.get("mode").and_then(|v| v.as_str()),
                    Some("direct_file" | "direct_file_ref")
                ) && value.get("direct_file_ref").is_none(),
                "workflow output requires inline contents"
            );
        }
    }
    Ok(declared
        .iter()
        .map(|d| CapturedOutput {
            machine_bytes: candidate
                .outputs
                .get(&d.output_name)
                .map(|s| s.as_bytes().to_vec()),
            companion_bytes: d
                .companion_output_name
                .as_ref()
                .and_then(|n| candidate.outputs.get(n))
                .map(|s| s.as_bytes().to_vec()),
            declared: d.clone(),
        })
        .collect())
}

/// Keep the operator's artifact list and execution-attempt readback pointing at
/// the same immutable output versions that drive the workflow.
pub(crate) async fn index_accepted(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    req: &CommitOutputs<'_>,
    generation: i64,
    declared: &[DeclaredOutput],
) -> Result<()> {
    let mut schemas = serde_json::Map::new();
    for output in declared {
        let schema = output.schema.as_ref();
        let contract = schema
            .map(|s| s.contract_id.as_str())
            .unwrap_or(&output.output_name);
        schemas.insert(
            output.output_name.clone(),
            serde_json::json!([
                contract,
                crate::contracts::artifact_format_for_machine_output(schema).to_string()
            ]),
        );
        if let Some(name) = &output.companion_output_name {
            schemas.insert(name.clone(), serde_json::json!([contract, "markdown"]));
        }
    }
    let run = req.run_id.to_string();
    sqlx::query("INSERT INTO artifacts
         (id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,
          provider,model,created_at,is_pinned,agent_execution_id)
         SELECT lower(hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)
                    ||'-8'||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))),
          v.run_id,s.stage_id,COALESCE(a.agent_id,'system'),v.name,info.value ->> 0,info.value ->> 1,
          'chainworks://runs/'||v.run_id||'/workflow-outputs/'||v.generation||'/'||v.name,
          v.sha256,o.size_bytes,COALESCE(a.provider,'control_plane'),a.model,g.created_at,0,a.id
         FROM workflow_output_versions v
         JOIN workflow_output_generations g USING(run_id,generation)
         JOIN workflow_output_objects o USING(sha256)
         JOIN stage_executions s ON s.id=g.stage_execution_id
         LEFT JOIN agent_executions a ON a.id=g.agent_execution_id
         JOIN json_each(?3) info ON info.key=v.name
         WHERE v.run_id=?1 AND v.generation=?2 AND NOT EXISTS
            (SELECT 1 FROM artifacts old WHERE old.run_id=v.run_id AND old.name=v.name
             AND old.file_path GLOB 'chainworks://*/workflow-outputs/*' AND
             old.file_path='chainworks://runs/'||v.run_id||'/workflow-outputs/'||v.generation||'/'||v.name)")
        .bind(run).bind(generation).bind(serde_json::Value::Object(schemas).to_string())
        .execute(&mut **tx).await?;
    let mut projected = false;
    for output in declared {
        let Some(schema) = &output.schema else {
            continue;
        };
        if !domain::artifact_contracts::known_contract_id(&schema.contract_id)
            || schema.contract_id == "run_state_projection_v1"
        {
            continue;
        }
        let Some(body) = req.outputs.get(&output.output_name) else {
            continue;
        };
        let uri = format!(
            "chainworks://runs/{}/workflow-outputs/{generation}/{}",
            req.run_id, output.output_name
        );
        let id: String = sqlx::query_scalar(
            "SELECT id FROM artifacts WHERE run_id=? AND file_path=?
                AND file_path GLOB 'chainworks://*/workflow-outputs/*'",
        )
        .bind(req.run_id.to_string())
        .bind(&uri)
        .fetch_one(&mut **tx)
        .await?;
        index_contract(
            tx,
            req,
            &schema.contract_id,
            &output.output_name,
            &uri,
            id.parse()?,
            body,
        )
        .await?;
        projected = true;
    }
    if projected {
        db::repos::artifact_contracts::rebuild_run_state_projection_tx(tx, req.run_id).await?;
    }
    let review_context_v1: bool = sqlx::query_scalar(
        "SELECT COALESCE(json_extract(workflow_snapshot_json, '$.workflow.review_context_contract_version') = 'v1', 0)
         FROM runs WHERE id = ?",
    )
    .bind(req.run_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    if review_context_v1 {
        crate::review_context_settlement::register_accepted_backlog_tx(
            &mut **tx,
            req.run_id,
            generation,
            req.outputs,
        )
        .await?;
        crate::review_context_settlement::record_author_coverage_tx(
            &mut **tx,
            req.run_id,
            req.outputs,
        )
        .await?;
    }
    Ok(())
}

async fn index_contract(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    req: &CommitOutputs<'_>,
    contract: &str,
    name: &str,
    uri: &str,
    id: domain::ids::ArtifactId,
    body: &str,
) -> Result<()> {
    use domain::artifact_contracts::*;
    let json: serde_json::Value = serde_json::from_str(body)?;
    let field = if contract == "audit_report_v1" {
        "implementation_status"
    } else {
        "status"
    };
    let status = json
        .get(field)
        .or_else(|| json.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    if contract == IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID {
        let summary = parse_implementation_self_assessment_v2(
            &json,
            ContractParseContext {
                run_id: req.run_id.to_string(),
                declared_contract_id: Some(contract.into()),
                canonical_artifact_path: uri.into(),
                raw_artifact_path: Some(uri.into()),
                ..Default::default()
            },
        );
        db::repos::artifact_contracts::persist_implementation_self_assessment_summary_tx(
            tx,
            req.run_id,
            id,
            contract,
            &summary,
            chrono::Utc::now(),
        )
        .await?;
    }
    let lineage: Option<(String,Option<String>)> = sqlx::query_as(
        "SELECT source_work_item_id,current_session_generation_id FROM artifact_source_generation_claims
         WHERE run_id=? AND stage_execution_id=? AND agent_execution_id=? LIMIT 1"
    ).bind(req.run_id.to_string()).bind(req.stage_execution_id).bind(req.agent_execution_id)
        .fetch_optional(&mut **tx).await?;
    let (work, session) = lineage
        .map(|(work, session)| (Some(work), session))
        .unwrap_or_default();
    db::repos::artifact_contracts::upsert_record_generation_tx(
        tx,
        ActiveArtifactGenerationInput {
            run_id: req.run_id,
            artifact_id: id,
            contract_id: contract.into(),
            canonical_path: name.into(),
            raw_path: uri.into(),
            raw_status: status.into(),
            generation_id: uri.into(),
            source_agent_execution_id: req.agent_execution_id.map(str::to_owned),
            source_stage_execution_id: Some(req.stage_execution_id.into()),
            source_session_generation_id: session,
            source_work_item_id: work,
            supersedes_generation_id: None,
            output_settlement:
                domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: Vec::new(),
        },
        body.as_bytes(),
    )
    .await
}

/// System evaluators declare their own JSON contracts and share the accepted artifact index.
pub(crate) async fn index_system_json(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    req: &CommitOutputs<'_>,
    generation: i64,
    contracts: &[(&str, &str)],
) -> Result<()> {
    ensure!(
        req.agent_execution_id.is_none(),
        "system output index requires a system producer"
    );
    let declared: Vec<_> = contracts
        .iter()
        .map(|&(name, contract)| DeclaredOutput {
            output_name: name.to_owned(),
            target_path: format!(
                "chainworks://runs/{}/workflow-outputs/{generation}/{name}",
                req.run_id
            ),
            schema: Some(workflow::plan::OutputSchema {
                contract_id: contract.to_owned(),
                format: "json".into(),
                human_format: None,
                machine_format: Some("json".into()),
                validation_mode: None,
                normalized_artifact_name: None,
                raw_artifact_name: None,
                required_fields: Vec::new(),
            }),
            reuse_policy: None,
            companion_output_name: None,
            companion_path: None,
        })
        .collect();
    index_accepted(tx, req, generation, &declared).await
}
