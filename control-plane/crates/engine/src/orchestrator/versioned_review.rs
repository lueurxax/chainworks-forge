//! P060 routing and review fan-in over accepted workflow output versions.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use db::repos::review_context::reviewer_assignments::routed_work_conn;
use db::repos::workflow_outputs::CommitOutputs;
use db::repos::{routing_receipts, stages, system_executions, workflow_outputs};
use domain::routing::{
    AgentSelectionPlanV1, ReviewCorpusBundleV2, ReviewRoutingMode, RoutingReceipt, SystemExecution,
};
use domain::stage::StageExecution;
use sqlx::PgPool;
use workflow::plan::{
    CompiledDynamicParallel, CompiledSelectedOutputsFrom, CompiledState, RunPlan,
};

use super::{p060_dynamic_review_output_name, Orchestrator};

pub(super) const SELECTION: &str = "agent_selection_plan_v1";
pub(super) const CORPUS: &str = "review_corpus_bundle_v2";

pub(super) async fn selection_at(
    pool: &PgPool,
    stage: &StageExecution,
    name: &str,
    frontier: i64,
) -> Result<Option<(AgentSelectionPlanV1, i64)>> {
    let Some(record) = workflow_outputs::read_at(pool, stage.run_id, name, frontier).await? else {
        return Ok(None);
    };
    if record.stage_execution_id != stage.id.to_string() {
        return Ok(None);
    }
    ensure!(
        record.agent_execution_id.is_none(),
        "P060: selection plan must be published by system routing"
    );
    let selection: AgentSelectionPlanV1 = serde_json::from_str(&record.content)
        .context("P060: invalid accepted reviewer selection")?;
    ensure!(
        !selection.selected_agents.is_empty(),
        "P060: empty accepted reviewer selection"
    );
    Ok(Some((selection, record.generation)))
}

/// The attempt that routed the reviewers of `stage`. A targeted retry runs one
/// agent of its source attempt again, so the accepted selection and reviews
/// stay with the earlier attempts. Only a retry authority proves such a step.
/// The review contract binds a pass to one attempt and never borrows another.
async fn routing_attempt(
    pool: &PgPool,
    plan: &RunPlan,
    stage: &StageExecution,
) -> Result<StageExecution> {
    let mut routed = stage.clone();
    while plan.versioned_outputs && !crate::review_context_handoff::enabled(plan) {
        let source: Option<String> = sqlx::query_scalar(
            "SELECT s.id FROM retry_stage_execution_authorities a
             JOIN stage_executions t ON t.id=a.target_stage_execution_id AND t.run_id=a.run_id
             JOIN agent_executions e ON e.id=a.source_agent_execution_id
             JOIN stage_executions s ON s.id=e.stage_execution_id AND s.run_id=a.run_id
              AND s.stage_id=t.stage_id AND s.iteration=t.iteration
              AND s.attempt_number<t.attempt_number
             WHERE a.run_id=$1 AND a.target_stage_execution_id=$2
               AND a.stage_id=t.stage_id AND a.entry_kind='targeted_agent_retry'",
        )
        .bind(routed.run_id.to_string())
        .bind(routed.id.to_string())
        .fetch_optional(pool)
        .await?;
        let Some(source) = source else { break };
        routed = stages::find_by_id(pool, source.parse()?)
            .await?
            .context("P060: retried stage attempt disappeared")?;
    }
    Ok(routed)
}

/// Reviewers of an earlier routing attempt that no attempt has completed yet.
pub(super) async fn unfinished_reviewers(
    pool: &PgPool,
    plan: &RunPlan,
    state: &CompiledState,
    stage: &StageExecution,
) -> Result<Option<(StageExecution, BTreeSet<String>)>> {
    let Some(dynamic) = &state.dynamic_parallel else {
        return Ok(None);
    };
    let routed = routing_attempt(pool, plan, stage).await?;
    if routed.id == stage.id {
        return Ok(None);
    }
    let head = workflow_outputs::current_generation(pool, stage.run_id).await?;
    let Some((selection, generation)) =
        selection_at(pool, &routed, &dynamic.selector_artifact, head).await?
    else {
        return Ok(None);
    };
    let mut unfinished = BTreeSet::new();
    for selected in selection.selected_agents {
        let name = p060_dynamic_review_output_name(&selected.agent_id);
        let accepted = workflow_outputs::read_at(pool, stage.run_id, &name, head)
            .await?
            .is_some_and(|record| record.base_generation == generation);
        if !accepted {
            unfinished.insert(selected.agent_id);
        }
    }
    Ok((!unfinished.is_empty()).then_some((routed, unfinished)))
}

pub(super) async fn publish_selection(
    orchestrator: &Orchestrator,
    stage: &StageExecution,
    frontier: i64,
    name: &str,
    plan: &AgentSelectionPlanV1,
    receipt: &RoutingReceipt,
    system: &SystemExecution,
) -> Result<()> {
    let stage_key = stage.id.to_string();
    let key = format!("p060:{stage_key}:{name}");
    let body = serde_json::to_string(plan)?;
    let outputs = BTreeMap::from([(name.to_owned(), body.clone())]);
    let req = CommitOutputs {
        run_id: stage.run_id,
        stage_execution_id: &stage_key,
        agent_execution_id: None,
        expected_generation: frontier,
        idempotency_key: &key,
        inputs: &["proposal_current".into()],
        outputs: &outputs,
    };
    let prepared = workflow_outputs::prepare(&orchestrator.pool, &req).await?;
    let mut tx = orchestrator
        .begin_orchestrator_transaction("orchestrator.PublishReviewSelection", &key)
        .await?;
    // A shadow run can resume between committing the observational and dispatch plans.
    // The acceptance and both audit records live in one transaction on either path.
    let prior_hash: Option<String> = sqlx::query_scalar(
        "SELECT v.sha256 FROM workflow_output_generations g JOIN workflow_output_versions v
         ON v.run_id=g.run_id AND v.generation=g.generation
         WHERE g.run_id=$1 AND g.idempotency_key=$2 AND v.name=$3",
    )
    .bind(stage.run_id.to_string())
    .bind(&key)
    .bind(name)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(hash) = prior_hash {
        ensure!(
            hash == db::evidence_spool::sha256_hex(body.as_bytes()),
            "P060: conflicting selection for an existing stage attempt"
        );
    } else {
        let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
        crate::workflow_records::index_system_json(&mut tx, &req, generation, &[(name, SELECTION)])
            .await?;
        system_executions::insert_tx(&mut tx, system).await?;
        routing_receipts::insert_tx(&mut tx, receipt).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) struct ReviewInputs {
    pub names: Vec<String>,
    pub generation: i64,
}

pub(super) async fn collect_inputs(
    orchestrator: &Orchestrator,
    run_plan: &RunPlan,
    stage: &StageExecution,
    from: &CompiledSelectedOutputsFrom,
    dynamic: Option<&CompiledDynamicParallel>,
    task_inputs: &[String],
) -> Result<ReviewInputs> {
    let pool = &orchestrator.pool;
    let context_v1 = crate::review_context_handoff::enabled(run_plan);
    let dynamic = dynamic.context("P060: selected review inputs require dynamic_parallel")?;
    ensure!(
        from.source_plan == dynamic.selector_artifact
            && from.output_contract == dynamic.output_contract,
        "P060: aggregation inputs disagree with the frozen dynamic reviewer contract"
    );
    let head = workflow_outputs::current_generation(pool, stage.run_id).await?;
    let stage_key = stage.id.to_string();
    // Recover the same input frontier if the process stopped after accepting the
    // bundle and before inserting the aggregator's work item.
    let previous = workflow_outputs::read_at(pool, stage.run_id, CORPUS, head)
        .await?
        .filter(|record| {
            record.stage_execution_id == stage_key && record.agent_execution_id.is_none()
        });
    if context_v1 {
        if let Some(record) = &previous {
            let manifest =
                crate::review_context_handoff::verified_corpus(pool, stage.run_id, record).await?;
            let mut names = task_inputs.to_vec();
            if !names.contains(&from.source_plan) {
                names.push(from.source_plan.clone());
            }
            if !names.iter().any(|name| name == CORPUS) {
                names.push(CORPUS.into());
            }
            ensure!(
                manifest["selection_plan_hash"].as_str().is_some(),
                "P113: pinned selection identity missing"
            );
            return Ok(ReviewInputs {
                names,
                generation: record.generation,
            });
        }
    }
    let frontier = previous
        .as_ref()
        .map_or(head, |record| record.base_generation);
    let snapshot = crate::workflow_records::ReadSnapshot::at(pool, stage.run_id, frontier).await?;
    let routed = routing_attempt(pool, run_plan, stage).await?;
    let (plan, selection_generation) = selection_at(pool, &routed, &from.source_plan, frontier)
        .await?
        .context("P060: no accepted selection for the current stage attempt")?;
    let mut names = vec![from.source_plan.clone()];
    let mut versions = Vec::new();
    let mut reviewers = Vec::new();
    let mut source_issues = Vec::new();
    for (index, selected) in plan.selected_agents.iter().enumerate() {
        let name = p060_dynamic_review_output_name(&selected.agent_id);
        ensure!(
            !names.contains(&name),
            "P060: selected reviewers share output {name}"
        );
        let record = snapshot
            .read(pool, &name)
            .await?
            .with_context(|| format!("P060: missing selected reviewer output {name}"))?;
        // The base generation is the selection that this review was routed by.
        ensure!(
            record.base_generation == selection_generation
                && (!context_v1 || record.stage_execution_id == stage_key),
            "P060: reviewer output {name} belongs to another stage attempt or selection"
        );
        let execution = record
            .agent_execution_id
            .as_deref()
            .context("P060: missing reviewer execution")?;
        let work = routed_work_conn(&mut *pool.acquire().await?, stage.run_id, execution)
            .await
            .with_context(|| format!("P060: reviewer output {name} has no routed work"))?;
        ensure!(
            work.id == format!("p060-dynamic:{}:{}:{index}", routed.id, plan.plan_hash)
                && work.stage_execution_id == record.stage_execution_id
                && work.payload["agent_id"] == selected.agent_id
                && work.payload["p060_binding_id"] == selected.materialization_binding_id,
            "P060: reviewer output {name} is not from its selected execution"
        );
        let reference = crate::review_context_handoff::InputRef::from(&record);
        if context_v1 {
            source_issues.extend(crate::review_context_handoff::source_issues(
                &reference,
                &serde_json::from_str::<serde_json::Value>(&record.content)?,
            )?);
        }
        versions.push(serde_json::json!({
            "producing_generation": record.generation, "source_sha256": record.sha256,
            "name": name, "generation": record.generation, "sha256": record.sha256,
            "agent_execution_id": execution, "stage_execution_id": record.stage_execution_id,
            "content": if context_v1 {Some(record.content)} else {None},
        }));
        names.push(name);
        reviewers.push(selected.agent_id.clone());
    }
    let bundle = ReviewCorpusBundleV2 {
        selected_review_artifacts: names[1..].to_vec(),
        reviewer_count: reviewers.len(),
        selected_reviewer_ids: reviewers,
        selection_plan_hash: plan.plan_hash.clone(),
        legacy_fixed_mode: plan.mode == ReviewRoutingMode::LegacyFixed,
        selection_plan: plan,
    };
    let mut dependencies = task_inputs.to_vec();
    for name in names {
        if !dependencies.contains(&name) {
            dependencies.push(name);
        }
    }
    let mut manifest = serde_json::to_value(bundle)?;
    manifest["selected_review_versions"] = versions.into();
    if context_v1 {
        let proposal = crate::workflow_records::pinned_record(
            pool,
            stage.run_id,
            "proposal_current",
            selection_generation,
        )
        .await?
        .context("P113: selection's reviewed proposal missing")?;
        let current = snapshot
            .read(pool, "proposal_current")
            .await?
            .context("P113: reviewed proposal missing")?;
        ensure!(
            crate::review_context_handoff::InputRef::from(&proposal)
                == crate::review_context_handoff::InputRef::from(&current),
            "P113: reviewed proposal changed after selection"
        );
        manifest["review_context_contract_version"] = "v1".into();
        manifest["run_id"] = serde_json::json!(stage.run_id);
        manifest["review_pass_id"] = stage_key.clone().into();
        manifest["stage_execution_id"] = stage_key.clone().into();
        manifest["attempt_number"] = stage.attempt_number.into();
        manifest["reviewed_proposal"] =
            serde_json::to_value(crate::review_context_handoff::InputRef::from(&proposal))?;
        manifest["source_issues"] = source_issues.into();
    }
    let outputs = BTreeMap::from([(CORPUS.to_owned(), serde_json::to_string(&manifest)?)]);
    let key = format!("p060:{stage_key}:{CORPUS}");
    let req = CommitOutputs {
        run_id: stage.run_id,
        stage_execution_id: &stage_key,
        agent_execution_id: None,
        expected_generation: frontier,
        idempotency_key: &key,
        inputs: &dependencies,
        outputs: &outputs,
    };
    // The writer reconstructs the frozen retained assignment, including bodies
    // outside this publication's declared input names. Pin only that exact
    // working set before preparation; the capability ends before either writer.
    let _validation_lease = if context_v1
        && db::review_storage::route(pool, stage.run_id).await?.backend
            == db::review_storage::POSTGRES_BACKEND
    {
        let (_, lease) = db::review_storage::body_cache::preflight(async {
            let selected_ids: Vec<String> =
                serde_json::from_value(manifest["selected_reviewer_ids"].clone())?;
            let role = selected_ids
                .first()
                .context("P113: missing selected reviewer")?;
            let mut conn = pool.acquire().await?;
            let assignment = crate::review_context_handoff::reviewer_assignment_conn(
                &mut conn,
                stage.run_id,
                &stage_key,
                &selected_ids,
                frontier,
            )
            .await?;
            let sources = crate::review_context_handoff::assignment_sources(
                &assignment,
                stage.run_id,
                &stage_key,
                role,
            )?;
            for source in &sources {
                db::repos::review_context::verify_source_tx(&mut conn, source).await?;
            }
            for selected in manifest["selected_review_versions"]
                .as_array()
                .context("P113: missing selected review publications")?
            {
                let source = domain::review_context::SourceReference {
                    run_id: stage.run_id,
                    name: selected["name"]
                        .as_str()
                        .context("P113: missing selected source name")?
                        .into(),
                    producing_generation: selected["producing_generation"]
                        .as_i64()
                        .context("P113: missing selected source generation")?,
                    source_sha256: selected["source_sha256"]
                        .as_str()
                        .context("P113: missing selected source hash")?
                        .into(),
                };
                db::repos::review_context::verify_source_tx(&mut conn, &source).await?;
            }
            Ok(())
        })
        .await?;
        Some(lease)
    } else {
        None
    };
    let prepared = workflow_outputs::prepare(pool, &req).await?;
    let mut tx = orchestrator
        .begin_orchestrator_transaction("orchestrator.PublishReviewCorpus", &key)
        .await?;
    if context_v1 {
        crate::review_context_settlement::accept_review_scope_and_decisions_tx(
            &mut tx,
            stage.run_id,
            &stage_key,
            &manifest,
            frontier,
        )
        .await?;
    }
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    crate::workflow_records::index_system_json(&mut tx, &req, generation, &[(CORPUS, CORPUS)])
        .await?;
    tx.commit().await?;
    if !dependencies.iter().any(|name| name == CORPUS) {
        dependencies.push(CORPUS.to_owned());
    }
    let names = if context_v1 {
        let mut names = task_inputs.to_vec();
        if !names.contains(&from.source_plan) {
            names.push(from.source_plan.clone());
        }
        if !names.iter().any(|name| name == CORPUS) {
            names.push(CORPUS.into());
        }
        names
    } else {
        dependencies
    };
    Ok(ReviewInputs { names, generation })
}
