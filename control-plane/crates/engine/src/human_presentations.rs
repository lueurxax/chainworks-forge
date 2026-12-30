//! Approved human material is also the authority for the implementation handoff.
use anyhow::{ensure, Context, Result};
use db::repos::{
    human_presentations::{self as human, approvals as presentation},
    workflow_outputs,
};
use domain::{
    human_presentations::{self as contract, PresentationContract, PresentationError as Error},
    ids::RunId,
};
use sqlx::PgPool;

const APPROVED: &str = "approved_proposal";

pub(crate) async fn refresh_and_notify(
    pool: &PgPool,
    approval: &str,
    events: &crate::event_bus::EventSender,
) -> Result<()> {
    let before = presentation::readback(pool, approval).await?;
    let after = presentation::refresh_approval(pool, approval).await?;
    if before != after {
        let approval = db::repos::approvals::find_by_id(pool, approval.parse()?)
            .await?
            .context("approval disappeared during presentation refresh")?;
        let _ = events.send(domain::events::DomainEvent::ApprovalRequested {
            run_id: approval.run_id,
            approval_id: approval.id,
            stage_id: approval.stage_id,
        });
    }
    Ok(())
}

pub(crate) struct ApprovedMaterial {
    material: human::VerifiedMaterial,
    pub generation: i64,
}

impl std::ops::Deref for ApprovedMaterial {
    type Target = human::HumanFile;
    fn deref(&self) -> &Self::Target {
        &self.material.file
    }
}

impl ApprovedMaterial {
    pub(crate) fn proposal_generation(&self) -> Result<i64> {
        let pin = self.manifest.inputs.iter().find(|pin| pin.name == "proposal_current");
        Ok(pin.ok_or(Error::Unavailable)?.generation)
    }
}

/// The saved bytes behind the latest accepted decision, checked against the
/// inputs that are current now. `None` means no immutable gate was approved.
pub(crate) async fn approved_material(
    pool: &PgPool,
    run: RunId,
) -> Result<Option<ApprovedMaterial>> {
    let Some((hash, version)) = presentation::approved_proposal_binding(pool, run).await? else {
        return Ok(None);
    };
    let material = human::verify_material(pool, run, &version).await?;
    let manifest = &material.file.manifest;
    ensure!(manifest.proposal_sha256.as_deref() == Some(&hash), Error::Unavailable);
    // Read the frontier first. A later publication then fails the pin check or
    // the expected generation of the freeze, never both.
    let generation = workflow_outputs::current_generation(pool, run).await?;
    presentation::require_current_pins_conn(&mut *pool.acquire().await?, run, &manifest.inputs)
        .await?;
    Ok(Some(ApprovedMaterial { material, generation }))
}

/// Whether this run ever owned an immutable request, or its frozen plan
/// declares one that has not been created yet.
pub(crate) async fn requires_approved_material(pool: &PgPool, run: RunId) -> Result<bool> {
    let source: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT r.workflow_snapshot_json,
                EXISTS(SELECT 1 FROM approval_presentation_requests p WHERE p.run_id=r.id)
         FROM runs r WHERE r.id=$1",
    )
    .bind(run.to_string())
    .fetch_optional(pool)
    .await?;
    let Some((snapshot, persisted)) = source else { return Ok(false) };
    Ok(persisted || declares_immutable(snapshot.as_deref())?)
}

fn declares_immutable(snapshot: Option<&str>) -> Result<bool> {
    let mode = contract::contract_from_snapshot(snapshot, contract::IMMUTABLE_GATE)?;
    Ok(mode == PresentationContract::ImmutableV1)
}

pub(crate) async fn verify_artifact(
    pool: &PgPool,
    run: &domain::run::Run,
    artifact: &domain::artifact::Artifact,
    material: &human::HumanFile,
) -> Result<()> {
    ensure!(artifact.file_path.starts_with("chainworks://"), Error::Unavailable);
    let record = workflow_outputs::read_artifact_uri(pool, run.id, &artifact.file_path).await?;
    verify_bytes(record.content.as_bytes(), material)?;
    ensure!(
        artifact.checksum_sha256 == material.manifest.proposal_sha256
            && artifact.size_bytes == Some(record.content.len() as i64),
        Error::VersionConflict
    );
    Ok(())
}

pub(crate) fn verify_bytes(bytes: &[u8], material: &human::HumanFile) -> Result<()> {
    ensure!(
        Some(contract::sha256(bytes)) == material.manifest.proposal_sha256,
        Error::VersionConflict
    );
    Ok(())
}

pub(crate) async fn invocation_payloads_for_execution(
    pool: &PgPool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: &str,
) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT payload_json FROM work_items
         WHERE kind = 'invoke_agent' AND run_id = $1
           AND forge.field(payload_json,'$.stage_execution_id') = $2
           AND forge.field(payload_json,'$.p058_claimed.agent_execution_id') = $3
         LIMIT 2",
    )
    .bind(run_id.to_string())
    .bind(stage_execution_id)
    .bind(agent_execution_id)
    .fetch_all(pool)
    .await
    .context("input_context_continuation_source_unavailable")
}

/// The execution whose inputs a provider turn uses. A continuation names the
/// original execution, because its own turn is observed separately.
pub(crate) struct DispatchSource<'a> {
    pub run_id: RunId,
    pub agent_execution_id: Option<&'a str>,
    pub stage_execution_id: Option<&'a str>,
    pub stage_id: Option<&'a str>,
    pub agent_id: &'a str,
}

/// Find implementation work from the original stage execution and the frozen
/// task inputs, even when a replay cannot rebuild the prompt manifest.
pub(crate) async fn dispatch_requires_approval(
    pool: &PgPool,
    source: &DispatchSource<'_>,
    binds_approved_proposal: bool,
) -> Result<bool> {
    let row: Option<(Option<String>, bool, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT r.workflow_snapshot_json,
                EXISTS(SELECT 1 FROM approval_presentation_requests p WHERE p.run_id=r.id),
                s.stage_id, s.id
         FROM runs r
         LEFT JOIN agent_executions ae ON ae.id=$1
         LEFT JOIN stage_executions s
           ON s.id=COALESCE(ae.stage_execution_id, ae.origin_stage_execution_id, $2) AND s.run_id=r.id
         WHERE r.id=$3",
    )
    .bind(source.agent_execution_id)
    .bind(source.stage_execution_id)
    .bind(source.run_id.to_string())
    .fetch_optional(pool)
    .await?;
    let Some((snapshot, persisted, original_stage, original_execution)) = row else {
        ensure!(!binds_approved_proposal, Error::Unavailable);
        return Ok(false);
    };
    if !persisted && !declares_immutable(snapshot.as_deref())? {
        return Ok(false);
    }
    if binds_approved_proposal {
        return Ok(true);
    }
    let snapshot: serde_json::Value =
        snapshot.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
    let mut payload = None;
    if let (Some(agent), Some(stage)) = (source.agent_execution_id, original_execution.as_deref()) {
        let found = invocation_payloads_for_execution(pool, source.run_id, stage, agent).await?;
        if let [only] = found.as_slice() {
            payload = Some(serde_json::from_str::<serde_json::Value>(only)?);
        }
    }
    frozen_task_requires_approved_proposal(
        &snapshot,
        original_stage.as_deref().or(source.stage_id),
        source.agent_id,
        payload.as_ref(),
    )
}

fn frozen_task_requires_approved_proposal(
    snapshot: &serde_json::Value,
    stage: Option<&str>,
    agent_id: &str,
    payload: Option<&serde_json::Value>,
) -> Result<bool> {
    let source_task =
        payload.filter(|payload| payload["agent_id"].as_str() == Some(agent_id)).and_then(|payload| {
            let name = payload["task_name"].as_str()?;
            let dynamic = payload["p060_dynamic_phase"].as_u64() == Some(0)
                && name.strip_prefix("dynamic_review_") == Some(agent_id);
            Some((name, dynamic))
        });
    let declares = |names: &[String]| names.iter().any(|name| name == APPROVED);
    // When the actual task of a stock implementation invocation cannot be
    // resolved, admission stays closed.
    let mut could_require = agent_id == "code_writer"
        && matches!(
            stage,
            Some(
                "state_7_implementation_started"
                    | "state_8_implementation_continued"
                    | "state_10_implementation_refined"
            )
        );
    let states = snapshot.get("states").or_else(|| snapshot.pointer("/workflow/states"));
    let Some(state) = stage.and_then(|id| states.and_then(|states| states.get(id))) else {
        return Ok(could_require);
    };
    let mut matched = Vec::new();
    for block in [state.get("run"), state.get("run_after_approval")]
        .into_iter()
        .flatten()
        .filter(|block| !block.is_null())
    {
        let block: workflow::definition::RunBlock =
            serde_json::from_value(block.clone()).context(Error::UnsupportedContract)?;
        if let Some(dynamic) = block.dynamic_parallel {
            let requires = declares(&dynamic.inputs);
            could_require |= requires;
            if source_task.is_some_and(|(_, is_dynamic)| is_dynamic) {
                matched.push(requires);
            }
        }
        for task in [block.sequence, block.parallel, block.then]
            .into_iter()
            .flatten()
            .flatten()
            .filter(|task| task.agent == agent_id)
        {
            let requires = declares(task.inputs.as_deref().unwrap_or_default());
            could_require |= requires;
            if source_task == Some((task.task.as_str(), false)) {
                matched.push(requires);
            }
        }
    }
    Ok(match matched.as_slice() {
        [requires] => *requires,
        _ => could_require,
    })
}

/// Last integrity barrier on the input selected for a provider turn, including
/// restored work, repairs and continuations.
pub(crate) async fn verify_dispatch(
    pool: &PgPool,
    request: &acp::ExecutionRequest,
    declared: &[String],
) -> Result<()> {
    let execution = request.agent_execution_id.map(|id| id.to_string());
    verify_dispatch_for_execution(pool, request, declared, execution.as_deref()).await
}

pub(crate) async fn verify_dispatch_for_execution(
    pool: &PgPool,
    request: &acp::ExecutionRequest,
    declared: &[String],
    agent_execution_id: Option<&str>,
) -> Result<()> {
    let prompt_manifest = acp::input_context::manifest_from_prompt(&request.prompt)?;
    let manifest = request.input_manifest.as_ref().or(prompt_manifest.as_ref());
    let records = manifest.and_then(acp::input_context::InputManifest::workflow_records);
    let selected: Vec<_> =
        records.unwrap_or_default().iter().filter(|record| record.name == APPROVED).collect();
    let source = DispatchSource {
        run_id: request.run_id,
        agent_execution_id,
        stage_execution_id: request
            .stage_execution_id
            .as_deref()
            .or(request.origin_stage_execution_id.as_deref()),
        stage_id: Some(&request.stage_id),
        agent_id: &request.agent_id,
    };
    let binds = declared.iter().any(|name| name == APPROVED) || !selected.is_empty();
    if !dispatch_requires_approval(pool, &source, binds).await? {
        return Ok(());
    }
    acp::input_context::validate_request(request)?;
    let [record] = selected.as_slice() else { return Err(Error::Unavailable.into()) };
    let material = approved_material(pool, request.run_id).await?.ok_or(Error::Unavailable)?;
    verify_bytes(record.content.as_bytes(), &material)?;
    // The writer orders this check against every publication of a pinned input.
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    presentation::require_current_pins_conn(&mut tx, request.run_id, &material.manifest.inputs)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
#[path = "human_presentations/tests.rs"]
mod tests;
