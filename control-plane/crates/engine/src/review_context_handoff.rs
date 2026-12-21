//! P113 exact, branch-specific reviewer-to-writer handoffs.
//!
//! This module checks identity and integrity. Recipient authorization belongs to
//! the delivery boundary, which must check these same references before ACP.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use db::repos::{
    workflow_conflicts,
    workflow_outputs::{self, OutputVersion},
};
use domain::{ids::RunId, stage::StageExecution};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use workflow::plan::{CompiledTask, RunPlan};

pub(crate) const CORPUS: &str = "review_corpus_bundle_v2";
const REQUIRED: [&str; 7] = [
    "idea_brief",
    "proposal_current",
    "proposal_review_summary",
    CORPUS,
    "score_lift_backlog",
    "proposal_fact_digest",
    "run_state",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct InputRef {
    pub name: String,
    pub producing_generation: i64,
    pub source_sha256: String,
    pub stage_execution_id: String,
    pub agent_execution_id: Option<String>,
}

impl From<&OutputVersion> for InputRef {
    fn from(record: &OutputVersion) -> Self {
        Self {
            name: record.name.clone(),
            producing_generation: record.generation,
            source_sha256: record.sha256.clone(),
            stage_execution_id: record.stage_execution_id.clone(),
            agent_execution_id: record.agent_execution_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct TransitionBinding {
    pub selected_transition_id: String,
    pub from_state: String,
    pub source_stage_execution_id: String,
    pub input: InputRef,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct WriterHandoff {
    pub schema_version: String,
    pub run_id: RunId,
    pub stage_execution_id: String,
    pub review_pass_id: String,
    /// Full enqueue frontier (includes a split transition output when applicable).
    pub accepted_generation: i64,
    pub accepted_review_generation: i64,
    pub inputs: Vec<InputRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reconstructed_sources: Vec<InputRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionBinding>,
}

pub(crate) fn enabled(plan: &RunPlan) -> bool {
    plan.review_context_contract_version.as_deref() == Some("v1")
}

pub(crate) fn corpus_ref(record: &OutputVersion, manifest: &Value) -> Value {
    json!({"run_id":record.run_id, "review_pass_id":manifest["review_pass_id"],
        "stage_execution_id":record.stage_execution_id, "attempt_number":record.attempt_number,
        "producing_generation":record.generation, "source_sha256":record.sha256})
}

mod inventory;
pub(crate) use inventory::source_issues;

pub(crate) async fn exact(
    pool: &PgPool,
    run: RunId,
    reference: &InputRef,
) -> Result<OutputVersion> {
    let record =
        workflow_outputs::read_at(pool, run, &reference.name, reference.producing_generation)
            .await?
            .context("P113: pinned source missing")?;
    ensure!(
        InputRef::from(&record) == *reference,
        "P113: pinned source integrity or producing generation mismatch"
    );
    Ok(record)
}

pub(crate) async fn verified_corpus(
    pool: &PgPool,
    run: RunId,
    record: &OutputVersion,
) -> Result<Value> {
    ensure!(
        record.agent_execution_id.is_none(),
        "P113: review corpus is not system-owned"
    );
    let mut manifest: Value = serde_json::from_str(&record.content)?;
    ensure!(
        manifest["review_context_contract_version"] == "v1"
            && manifest["run_id"] == json!(run)
            && manifest["stage_execution_id"] == record.stage_execution_id
            && manifest["attempt_number"] == record.attempt_number,
        "P113: invalid system reviewer manifest identity"
    );
    let proposal: InputRef = serde_json::from_value(manifest["reviewed_proposal"].clone())?;
    exact(pool, run, &proposal).await?;
    let mut reconstructed = Vec::new();
    for reference in corpus_sources(&manifest)? {
        let source = if let Ok(source) = exact(pool, run, &reference).await {
            source
        } else {
            let retained = manifest["selected_review_versions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|value| {
                    serde_json::from_value::<InputRef>((*value).clone())
                        .is_ok_and(|v| v == reference)
                })
                .and_then(|value| value["content"].as_str())
                .context("P113: pinned source reconstruction unavailable")?;
            ensure!(
                db::evidence_spool::sha256_hex(retained.as_bytes()) == reference.source_sha256,
                "P113: pinned source reconstruction integrity mismatch"
            );
            restore_source_projection(pool, run, record, &reference, retained).await?;
            reconstructed.push(reference.clone());
            exact(pool, run, &reference).await?
        };
        source_issues(&reference, &serde_json::from_str(&source.content)?)?;
    }
    if !reconstructed.is_empty() {
        manifest["p113_reconstructed_sources"] = serde_json::to_value(reconstructed)?;
    }
    Ok(manifest)
}

/// Authorization must cover these originals even when their bytes are copied into derived inputs.
pub(crate) fn corpus_sources(manifest: &Value) -> Result<Vec<InputRef>> {
    let values = manifest["selected_review_versions"]
        .as_array()
        .context("P113: missing complete selected sources")?;
    ensure!(!values.is_empty(), "P113: empty selected reviewer manifest");
    values
        .iter()
        .map(|value| Ok(serde_json::from_value(value.clone())?))
        .collect()
}

/// Called before accepting any v1 agent output publication. Summary and backlog
/// must be one transaction and explicitly address the pinned engine manifest.
pub(crate) async fn validate_review_acceptance(
    pool: &PgPool,
    run: RunId,
    stage_execution_id: &str,
    input_generation: i64,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    ensure!(
        !outputs.contains_key(CORPUS),
        "P113: agent cannot publish system review corpus"
    );
    if !outputs.contains_key("proposal_review_summary")
        && !outputs.contains_key("score_lift_backlog")
    {
        return Ok(());
    }
    let corpus = workflow_outputs::read_at(pool, run, CORPUS, input_generation)
        .await?
        .context("P113: no pinned system reviewer manifest")?;
    ensure!(
        corpus.stage_execution_id == stage_execution_id,
        "P113: reviewer manifest belongs to another stage attempt"
    );
    let manifest = verified_corpus(pool, run, &corpus).await?;
    let summary: Value = serde_json::from_str(
        outputs
            .get("proposal_review_summary")
            .context("P113: atomic review summary missing")?,
    )?;
    let backlog: Value = serde_json::from_str(
        outputs
            .get("score_lift_backlog")
            .context("P113: atomic review backlog missing")?,
    )?;
    validate_pass(
        &summary,
        &backlog,
        &corpus_ref(&corpus, &manifest),
        &manifest,
    )?;
    // File and API publishers both validate exact criterion evidence before any
    // output becomes accepted. Settlement repeats this check in the write transaction.
    crate::review_context_settlement::backlog_items(
        &mut *pool.acquire().await?,
        run,
        input_generation,
        &backlog,
    )
    .await?;
    Ok(())
}

fn validate_pass(
    summary: &Value,
    backlog: &Value,
    reference: &Value,
    manifest: &Value,
) -> Result<()> {
    ensure!(
        summary["review_corpus_ref"] == *reference && backlog["review_corpus_ref"] == *reference,
        "P113: accepted review must pin exact system manifest"
    );
    ensure!(
        summary["review_pass_id"] == manifest["review_pass_id"]
            && backlog["review_pass_id"] == manifest["review_pass_id"],
        "P113: review pass identity mismatch"
    );
    let universe = manifest["source_issues"]
        .as_array()
        .context("P113: issue inventory missing")?;
    let mut all = BTreeSet::new();
    for issue in universe {
        all.insert(serde_json::to_string(issue)?);
    }
    let mut linked = BTreeSet::new();
    let mut item_ids = BTreeSet::new();
    for item in backlog["items"]
        .as_array()
        .context("P113: backlog items missing")?
    {
        let id = item["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("P113: item id missing")?;
        ensure!(item_ids.insert(id), "P113: duplicate backlog item");
        let ids = item["source_issue_ids"]
            .as_array()
            .context("P113: source_issue_ids missing")?;
        ensure!(!ids.is_empty(), "P113: source_issue_ids empty");
        let mut item_links = BTreeSet::new();
        for id in ids {
            let matches: Vec<_> = universe
                .iter()
                .filter(|source| {
                    if let Some(id) = id.as_str() {
                        source["issue_id"] == id
                    } else {
                        source["issue_id"] == id["issue_id"]
                            && source["source"]["name"] == id["source"]["name"]
                            && source["source"]["producing_generation"]
                                == id["source"]["producing_generation"]
                            && source["source"]["source_sha256"] == id["source"]["source_sha256"]
                            && id["source"]["run_id"]
                                .as_str()
                                .is_none_or(|run| manifest["run_id"] == run)
                    }
                })
                .collect();
            ensure!(
                matches.len() == 1,
                "P113: absent, ambiguous, or stale source issue reference"
            );
            let key = serde_json::to_string(matches[0])?;
            ensure!(
                item_links.insert(key.clone()),
                "P113: duplicate item source issue"
            );
            linked.insert(key);
        }
    }
    ensure!(
        linked == all,
        "P113: review backlog omitted a selected source issue"
    );
    Ok(())
}

/// Build the complete immutable input set before enqueue. Failure is persisted
/// as a stage hold by the orchestrator and never reaches a provider.
pub(crate) async fn prepare_writer_handoff(
    pool: &PgPool,
    run: RunId,
    stage: &StageExecution,
    plan: &RunPlan,
    task: &CompiledTask,
) -> Result<Option<WriterHandoff>> {
    if !enabled(plan) || task.task_name != "refine_proposal" {
        return Ok(None);
    }
    ensure!(
        task.inputs.len() == 7
            && REQUIRED
                .iter()
                .all(|n| task.inputs.iter().filter(|v| v.as_str() == *n).count() == 1),
        "P113: incomplete ordinary writer input contract"
    );
    let head = workflow_outputs::current_generation(pool, run).await?;
    let summary = workflow_outputs::read_at(pool, run, "proposal_review_summary", head)
        .await?
        .context("P113: summary missing")?;
    let backlog = workflow_outputs::read_at(pool, run, "score_lift_backlog", head)
        .await?
        .context("P113: backlog missing")?;
    ensure!(
        summary.generation == backlog.generation
            && summary.stage_execution_id == backlog.stage_execution_id,
        "P113: review summary/backlog are not one accepted pass"
    );
    let summary_json: Value = serde_json::from_str(&summary.content)?;
    let backlog_json: Value = serde_json::from_str(&backlog.content)?;
    let reference = &summary_json["review_corpus_ref"];
    let corpus_generation = reference["producing_generation"]
        .as_i64()
        .context("P113: missing accepted corpus generation")?;
    let corpus = workflow_outputs::read_at(pool, run, CORPUS, corpus_generation)
        .await?
        .context("P113: accepted corpus missing")?;
    ensure!(
        corpus.generation == corpus_generation,
        "P113: wrong corpus producing generation"
    );
    let manifest = verified_corpus(pool, run, &corpus).await?;
    ensure!(
        summary.stage_execution_id == corpus.stage_execution_id,
        "P113: summary is from another system reviewer manifest attempt"
    );
    validate_pass(
        &summary_json,
        &backlog_json,
        &corpus_ref(&corpus, &manifest),
        &manifest,
    )?;
    let mut inputs = Vec::new();
    for name in &task.inputs {
        let record = if name == CORPUS {
            workflow_outputs::read_at(pool, run, name, corpus_generation).await?
        } else {
            workflow_outputs::read_at(pool, run, name, head).await?
        }
        .with_context(|| format!("P113: mandatory writer input {name} missing"))?;
        if matches!(
            name.as_str(),
            "proposal_review_summary" | "score_lift_backlog" | "proposal_fact_digest"
        ) {
            ensure!(
                record.generation == summary.generation
                    && record.stage_execution_id == summary.stage_execution_id,
                "P113: accepted pass input from another generation"
            );
        }
        if name == "proposal_current" {
            let proposal: InputRef = serde_json::from_value(manifest["reviewed_proposal"].clone())?;
            ensure!(
                InputRef::from(&record) == proposal,
                "P113: proposal changed since accepted review"
            );
        }
        inputs.push(InputRef::from(&record));
    }
    let cursor = workflow_conflicts::get_transition_cursor(pool, run)
        .await?
        .context("P113: writer transition cursor missing")?;
    ensure!(
        cursor.selected_next_state_id.as_deref() == Some(stage.stage_id.as_str()),
        "P113: writer transition cursor targets another state"
    );
    let source = latest_stage(pool, run, &cursor.current_state_id).await?;
    let packet: Value = serde_json::from_str(
        source
            .evidence_packet_json
            .as_deref()
            .context("P113: exact writer transition evidence missing")?,
    )?;
    let selected = cursor
        .selected_transition_id
        .context("P113: selected writer transition missing")?;
    let pinned = &packet["p113_writer_transitions"][&selected];
    let selected_summary: InputRef = serde_json::from_value(pinned["review_summary"].clone())
        .context("P113: transition review summary binding missing")?;
    ensure!(
        InputRef::from(&summary) == selected_summary,
        "P113: accepted review summary changed after transition"
    );
    ensure!(
        pinned["selected_transition_id"] == selected
            && pinned["to_state_id"] == stage.stage_id
            && pinned["source_stage_execution_id"] == source.id.to_string(),
        "P113: writer transition evidence mismatch"
    );
    let mut transition = None;
    if let Some(binding) = task
        .conditional_inputs
        .iter()
        .find(|binding| binding.from_state == cursor.current_state_id)
    {
        let graph = plan
            .states
            .get(&binding.from_state)
            .context("P113: split source state missing")?;
        let index = graph
            .transitions
            .iter()
            .position(|t| t.to == stage.stage_id && t.condition == binding.when)
            .context("P113: split graph transition missing")?;
        ensure!(
            selected == format!("{}__to__{}__{}", binding.from_state, stage.stage_id, index),
            "P113: split transition identity mismatch"
        );
        let input: InputRef = serde_json::from_value(pinned["input"].clone())
            .context("P113: mandatory split input binding missing")?;
        let record = exact(pool, run, &input)
            .await
            .context("P113: mandatory branch input unavailable")?;
        ensure!(
            record.stage_execution_id == source.id.to_string(),
            "P113: split plan belongs to another attempt"
        );
        let latest = workflow_outputs::read_at(pool, run, &binding.name, head)
            .await?
            .context("P113: split plan missing")?;
        ensure!(
            InputRef::from(&latest) == input,
            "P113: split plan changed after accepted transition"
        );
        validate_split(&record.content)?;
        inputs.push(input.clone());
        transition = Some(TransitionBinding {
            selected_transition_id: selected,
            from_state: binding.from_state.clone(),
            source_stage_execution_id: source.id.to_string(),
            input,
        });
    } else {
        ensure!(
            pinned["input"].is_null(),
            "P113: ordinary transition carries stale split plan"
        );
    }
    let reconstructed_sources = manifest
        .get("p113_reconstructed_sources")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    Ok(Some(WriterHandoff {
        schema_version: "review_context_handoff_v1".into(),
        run_id: run,
        stage_execution_id: stage.id.to_string(),
        review_pass_id: manifest["review_pass_id"]
            .as_str()
            .context("P113: manifest review pass missing")?
            .into(),
        accepted_generation: head,
        accepted_review_generation: summary.generation,
        inputs,
        reconstructed_sources,
        transition,
    }))
}

/// Reconstruct bytes exclusively from the persisted exact manifest on retry or restart.
pub(crate) async fn verified_inputs(
    pool: &PgPool,
    run: RunId,
    handoff: &WriterHandoff,
) -> Result<Vec<acp::input_context::WorkflowInput>> {
    let started = std::time::Instant::now();
    let result = verified_inputs_inner(pool, run, handoff).await;
    let reason = result.as_ref().err().map(|error| {
        if error.to_string().contains("pinned source") {
            "selection_manifest_mismatch"
        } else {
            "writer_input_manifest_incomplete"
        }
    });
    observe_package_phase(
        pool,
        run,
        &handoff.stage_execution_id,
        "revalidation",
        started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        reason,
    )
    .await?;
    result
}

async fn verified_inputs_inner(
    pool: &PgPool,
    run: RunId,
    handoff: &WriterHandoff,
) -> Result<Vec<acp::input_context::WorkflowInput>> {
    ensure!(
        handoff.run_id == run && handoff.schema_version == "review_context_handoff_v1",
        "P113: handoff identity mismatch"
    );
    ensure!(
        handoff.inputs.len() == if handoff.transition.is_some() { 8 } else { 7 },
        "P113: incomplete persisted handoff"
    );
    let head = workflow_outputs::current_generation(pool, run).await?;
    ensure!(
        head >= handoff.accepted_generation,
        "P113: persisted enqueue frontier is unavailable"
    );
    let mut inputs = Vec::new();
    let mut names = BTreeSet::new();
    for reference in &handoff.inputs {
        ensure!(
            names.insert(reference.name.as_str()),
            "P113: duplicate persisted input"
        );
        let record = exact(pool, run, reference).await?;
        let current = workflow_outputs::read_at(pool, run, &reference.name, head)
            .await?
            .context("P113: required input disappeared since enqueue")?;
        ensure!(
            InputRef::from(&current) == *reference,
            "P113: required input changed since enqueue"
        );
        if record.name == CORPUS {
            let manifest = verified_corpus(pool, run, &record).await?;
            let reconstructed: Vec<InputRef> = manifest
                .get("p113_reconstructed_sources")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            if !reconstructed.is_empty() {
                db::repos::review_context_admission::disable_admission(
                    pool,
                    "selection_manifest_mismatch",
                )
                .await?;
                let stage =
                    db::repos::stages::find_by_id(pool, handoff.stage_execution_id.parse()?)
                        .await?
                        .context("P113: reconstructed package stage missing")?;
                ensure!(
                    stage.run_id == run,
                    "P113: reconstructed package stage scope mismatch"
                );
                let mut diagnostic: Value = stage
                    .validation_failure_json
                    .map(|value| serde_json::from_str(&value))
                    .transpose()?
                    .unwrap_or(json!({}));
                diagnostic["schema_version"] = json!("review_context_package_v1");
                diagnostic["review_package_status"] = json!("complete");
                diagnostic["review_package_reason_code"] =
                    json!("selection_manifest_reconstructed");
                diagnostic["review_pass_id"] = json!(handoff.review_pass_id);
                diagnostic["accepted_review_generation"] =
                    json!(handoff.accepted_review_generation);
                diagnostic["reconstruction_attempted"] = json!(true);
                diagnostic["reconstructed_sources"] = json!(reconstructed);
                db::repos::stages::update_validation_failure_json(
                    pool,
                    stage.id,
                    &diagnostic.to_string(),
                )
                .await?;
            }
        }
        inputs.push(acp::input_context::WorkflowInput {
            name: record.name,
            generation: record.generation,
            sha256: record.sha256,
            content: record.content,
        });
    }
    ensure!(
        REQUIRED.iter().all(|n| names.contains(n)),
        "P113: mandatory persisted input missing"
    );
    if let Some(binding) = &handoff.transition {
        ensure!(
            handoff.inputs.contains(&binding.input)
                && binding.input.name == "proposal_decomposition_plan",
            "P113: persisted split binding mismatch"
        );
    } else {
        ensure!(
            !names.contains("proposal_decomposition_plan"),
            "P113: stale split plan in ordinary refine"
        );
    }
    Ok(inputs)
}

pub(crate) use db::repos::review_context::reviewer_assignments::{assignment_sources, AssignedReviewItem, ReviewScopeAssignment};

pub(crate) async fn reviewer_assignment(
    pool: &PgPool,
    run: RunId,
    stage: &StageExecution,
    selection: &domain::routing::AgentSelectionPlanV1,
    frontier: Option<i64>,
) -> Result<ReviewScopeAssignment> {
    use sqlx::Connection;
    let started = std::time::Instant::now();
    let result = async {
        let frontier = match frontier {
            Some(value) => value,
            None => workflow_outputs::current_generation(pool, run).await?,
        };
        let owners: Vec<_> = selection
            .selected_agents
            .iter()
            .map(|agent| agent.agent_id.clone())
            .collect();
        let mut conn = pool.acquire().await?;
        let mut tx = conn.begin().await?;
        let assignment =
            reviewer_assignment_conn(&mut tx, run, &stage.id.to_string(), &owners, frontier)
                .await?;
        tx.commit().await?;
        drop(conn);
        ensure_assignment_sources(pool, &assignment).await?;
        Ok(assignment)
    }
    .await;
    if result.is_err() {
        db::repos::review_context_admission::disable_admission(pool, "selection_manifest_mismatch")
            .await?;
        observe_package_phase(
            pool,
            run,
            &stage.id.to_string(),
            "assembly",
            started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            Some("selection_manifest_mismatch"),
        )
        .await?;
    }
    result
}

/// The same durable snapshot is rebuilt at fan-in before any new scope head is
/// published, so a changed origin/cohort cannot silently replace the dispatch.
pub(crate) async fn reviewer_assignment_conn(
    conn: &mut sqlx::PgConnection,
    run: RunId,
    stage: &str,
    owners: &[String],
    frontier: i64,
) -> Result<ReviewScopeAssignment> {
    let proposal = workflow_outputs::read_at_conn(conn, run, "proposal_current", frontier)
        .await?
        .context("P113: reviewer assignment proposal missing")?;
    let retained = db::repos::review_context::current_scope_plans_conn(conn, run).await?;
    let mut origins = Vec::new();
    let mut items = Vec::new();
    for pass in retained.into_values() {
        origins.push(pass.source_review_pass_id.clone());
        for item in pass.items {
            ensure!(
                item.run_id == run && item.source_review_pass_id == pass.source_review_pass_id,
                "P113: retained item origin mismatch"
            );
            items.push(AssignedReviewItem {
                source_review_pass_id: item.source_review_pass_id,
                item_id: item.item_id,
                item_revision: item.item_revision,
                previous_item_revision: item.previous_item_revision,
                obligation: item.obligation,
                required_criterion_ids: item
                    .criteria
                    .iter()
                    .filter(|criterion| criterion.required)
                    .map(|criterion| criterion.criterion_id.clone())
                    .collect(),
                criteria: item.criteria,
                assigned_agent_ids: owners.to_vec(),
            });
        }
    }
    if let Some(backlog) =
        workflow_outputs::read_at_conn(conn, run, "score_lift_backlog", frontier).await?
    {
        let value: Value = serde_json::from_str(&backlog.content)?;
        let delivery_origin = value["review_pass_id"]
            .as_str()
            .context("P113: latest backlog origin missing")?;
        for item in value["items"]
            .as_array()
            .context("P113: latest backlog items missing")?
        {
            let origin = item["source_review_pass_id"]
                .as_str()
                .unwrap_or(delivery_origin);
            let id = item["id"]
                .as_str()
                .context("P113: latest backlog item id missing")?;
            let revision = item["item_revision"].as_i64().unwrap_or(1);
            ensure!(
                items
                    .iter()
                    .any(|retained| retained.source_review_pass_id == origin
                        && retained.item_id == id
                        && retained.item_revision == revision),
                "P113: latest accepted backlog item has no durable origin-qualified head"
            );
        }
    }
    Ok(ReviewScopeAssignment {
        schema_version: "review_scope_assignment_v1".into(),
        policy_id: "selected_reviewers_all_required".into(),
        run_id: run,
        review_pass_id: stage.into(),
        source_review_pass_id: if origins.len() == 1 {
            origins.first().cloned()
        } else {
            None
        },
        source_review_pass_ids: origins,
        reviewed_proposal: domain::review_context::SourceReference {
            run_id: run,
            name: proposal.name,
            producing_generation: proposal.generation,
            source_sha256: proposal.sha256,
        },
        selected_agent_ids: owners.to_vec(),
        items,
    })
}

async fn latest_stage(pool: &PgPool, run: RunId, state: &str) -> Result<StageExecution> {
    db::repos::stages::latest_transition_source(pool, run, state)
        .await?
        .context("P113: transition source stage missing")
}

fn validate_split(content: &str) -> Result<()> {
    let payload: Value = serde_json::from_str(content)?;
    ensure!(
        payload["requires_split"] == true
            && payload["split_candidates"]
                .as_array()
                .is_some_and(|v| !v.is_empty()
                    && v.iter().all(
                        |c| c["candidate_id"].as_str().is_some_and(|v| !v.is_empty())
                            && c["reason"].as_str().is_some_and(|v| !v.is_empty())
                    )),
        "P113: required split plan lacks candidate ids or reasons"
    );
    Ok(())
}

/// The stock writer can consume its declared split input independently of P113.
pub(crate) async fn conditional_writer_input(
    pool: &PgPool,
    run: RunId,
    stage: &StageExecution,
    plan: &RunPlan,
    task: &CompiledTask,
) -> Result<Option<(i64, InputRef)>> {
    if !plan.versioned_outputs || enabled(plan) || task.conditional_inputs.is_empty() {
        return Ok(None);
    }
    let Some(cursor) = workflow_conflicts::get_transition_cursor(pool, run).await? else {
        ensure!(stage.stage_id == plan.initial_state && stage.iteration <= 1, "writer transition cursor missing");
        return Ok(None);
    };
    ensure!(
        cursor.selected_next_state_id.as_deref() == Some(&stage.stage_id),
        "writer transition cursor targets a different stage"
    );
    let Some(binding) = task
        .conditional_inputs
        .iter()
        .find(|c| c.from_state == cursor.current_state_id)
    else {
        return Ok(None);
    };
    let selected = cursor
        .selected_transition_id
        .context("missing selected transition")?;
    let applies = plan.states[&binding.from_state]
        .transitions
        .iter()
        .enumerate()
        .any(|(i, t)| {
            t.to == stage.stage_id
                && t.condition == binding.when
                && selected == format!("{}__to__{}__{}", binding.from_state, stage.stage_id, i)
        });
    if !applies {
        return Ok(None);
    }
    let source = latest_stage(pool, run, &binding.from_state).await?;
    let packet: Value = serde_json::from_str(
        source
            .evidence_packet_json
            .as_deref()
            .context("required writer input was never bound")?,
    )?;
    let pinned = &packet["p113_writer_transitions"][selected];
    let input: InputRef = serde_json::from_value(pinned["input"].clone())?;
    ensure!(
        input.name == binding.name
            && input.stage_execution_id == source.id.to_string()
            && pinned["to_state_id"] == stage.stage_id,
        "conditional input binding mismatch"
    );
    let frontier = pinned["snapshot_generation"]
        .as_i64()
        .context("missing conditional frontier")?;
    let record = workflow_outputs::read_at(pool, run, &input.name, frontier)
        .await?
        .context("pinned conditional input unavailable")?;
    ensure!(
        input == InputRef::from(&record),
        "conditional input version changed"
    );
    Ok(Some((frontier, input)))
}

/// Pin the transition's exact required evidence when the graph accepts it,
/// before moving the run cursor. A replay may never replace this binding.
pub(crate) async fn pin_writer_transition(
    pool: &PgPool,
    run: RunId,
    from: &str,
    to: &str,
    selected: &str,
    plan: &RunPlan,
) -> Result<()> {
    let Some(pinned) = writer_transition(pool, run, from, to, selected, plan).await? else {
        return Ok(());
    };
    let stage = pinned["source_stage_execution_id"].as_str().context("missing pin source")?;
    let mut tx =
        db::writer::begin_repository_transaction(pool, "stages.update_evidence_packet_json")
            .await?;
    let packet: Option<String> = sqlx::query_scalar(
        "SELECT evidence_packet_json FROM stage_executions WHERE id=$1 AND run_id=$2",
    )
    .bind(stage)
    .bind(run.to_string())
    .fetch_one(&mut **tx)
    .await?;
    let mut packet: Value = packet
        .map(|text| serde_json::from_str(&text))
        .transpose()?
        .unwrap_or(json!({}));
    if !packet["p113_writer_transitions"][selected].is_null() {
        ensure!(
            packet["p113_writer_transitions"][selected]["input"] == pinned["input"]
                && packet["p113_writer_transitions"][selected]["review_summary"]
                    == pinned["review_summary"],
            "P113: accepted split transition evidence changed"
        );
    } else {
        if packet["p113_writer_transitions"].is_null() {
            packet["p113_writer_transitions"] = json!({});
        }
        packet["p113_writer_transitions"][selected] = pinned.clone();
        sqlx::query("UPDATE stage_executions SET evidence_packet_json=$1 WHERE id=$2 AND run_id=$3")
            .bind(packet.to_string())
            .bind(stage)
            .bind(run.to_string())
            .execute(&mut **tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn writer_transition(
    pool: &PgPool,
    run: RunId,
    from: &str,
    to: &str,
    selected: &str,
    plan: &RunPlan,
) -> Result<Option<Value>> {
    if !plan.versioned_outputs && !enabled(plan) {
        return Ok(None);
    }
    let Some(task) = plan.states.get(to).and_then(|state| {
        state
            .tasks
            .iter()
            .find(|task| task.task_name == "refine_proposal")
    }) else {
        return Ok(None);
    };
    let binding = task.conditional_inputs.iter().find(|binding| {
        binding.from_state == from
            && plan.states[from]
                .transitions
                .iter()
                .enumerate()
                .any(|(i, t)| {
                    t.to == to
                        && t.condition == binding.when
                        && selected == format!("{from}__to__{to}__{i}")
                })
    });
    if !enabled(plan) && binding.is_none() {
        return Ok(None);
    }
    let stage = latest_stage(pool, run, from).await?;
    let frontier = match crate::workflow_records::ReadSnapshot::active(run) {
        Some(snapshot) => snapshot.generation,
        None => workflow_outputs::current_generation(pool, run).await?,
    };
    let input = if let Some(binding) = binding {
        let record = workflow_outputs::read_at(pool, run, &binding.name, frontier)
            .await?
            .context("required input missing at transition selection")?;
        ensure!(
            record.stage_execution_id == stage.id.to_string(),
            "conditional input belongs to another producing attempt"
        );
        if enabled(plan) {
            validate_split(&record.content)?;
        }
        Some(InputRef::from(&record))
    } else {
        None
    };
    let summary = if enabled(plan) {
        let record = workflow_outputs::read_at(pool, run, "proposal_review_summary", frontier)
            .await?
            .context("P113: review summary missing at transition selection")?;
        Some(InputRef::from(&record))
    } else {
        None
    };
    let pinned = json!({"selected_transition_id":selected,"source_stage_execution_id":stage.id,
        "to_state_id":to,"snapshot_generation":frontier,"review_summary":summary,"input":input});
    Ok(Some(pinned))
}

/// Repair an absent index row only. The original generation/producer and the
/// immutable object must still exist and verify; no accepted bytes are replaced.
async fn restore_source_projection(
    pool: &PgPool,
    run: RunId,
    corpus: &OutputVersion,
    reference: &InputRef,
    retained: &str,
) -> Result<()> {
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    restore_source_projection_tx(&mut tx, run, reference, retained).await?;
    db::repos::review_context_admission::disable_admission_tx(
        &mut tx,
        "selection_manifest_mismatch",
    )
    .await?;
    let packet: Option<String> = sqlx::query_scalar("SELECT validation_failure_json FROM stage_executions WHERE id=$1 AND run_id=$2 AND attempt_number=$3")
        .bind(&corpus.stage_execution_id).bind(run.to_string()).bind(corpus.attempt_number).fetch_one(&mut **tx).await?;
    let mut packet: Value = packet
        .map(|value| serde_json::from_str(&value))
        .transpose()?
        .unwrap_or(json!({}));
    let diagnosis = packet.as_object_mut().context("invalid stage diagnostic")?.entry("selection_source_reconstruction").or_insert_with(||json!({
        "reason":"selection_manifest_reconstructed","run_id":run,"review_pass_id":corpus.stage_execution_id,
        "attempt_number":corpus.attempt_number,"manifest_generation":corpus.generation,"sources":[]
    }));
    ensure!(
        diagnosis["manifest_generation"] == corpus.generation,
        "conflicting original selection generation"
    );
    let sources = diagnosis["sources"]
        .as_array_mut()
        .context("invalid source repair diagnostic")?;
    let source = serde_json::to_value(reference)?;
    if !sources.contains(&source) {
        sources.push(source);
    }
    sqlx::query("UPDATE stage_executions SET validation_failure_json=$1 WHERE id=$2 AND run_id=$3")
        .bind(packet.to_string())
        .bind(&corpus.stage_execution_id)
        .bind(run.to_string())
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn restore_source_projection_tx(
    conn: &mut sqlx::PgConnection,
    run: RunId,
    reference: &InputRef,
    retained: &str,
) -> Result<()> {
    let producer:Option<(String,Option<String>)>=sqlx::query_as("SELECT stage_execution_id,agent_execution_id FROM workflow_output_generations WHERE run_id=$1 AND generation=$2")
        .bind(run.to_string()).bind(reference.producing_generation).fetch_optional(&mut *conn).await?;
    ensure!(
        producer
            == Some((
                reference.stage_execution_id.clone(),
                reference.agent_execution_id.clone()
            )),
        "P113: pinned source original producer unavailable"
    );
    let object_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_output_objects WHERE sha256=$1)")
            .bind(&reference.source_sha256)
            .fetch_one(&mut *conn)
            .await?;
    ensure!(
        object_exists,
        "P113: pinned source immutable object unavailable"
    );
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::bigint AS generation, ($3)::text AS name, ($4)::text AS sha256
)
INSERT INTO workflow_output_versions (run_id,generation,name,sha256)
    SELECT excluded.run_id,excluded.generation,excluded.name,excluded.sha256 FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_output_versions WHERE (workflow_output_versions.run_id=excluded.run_id AND workflow_output_versions.name=excluded.name AND workflow_output_versions.generation=excluded.generation))")
        .bind(run.to_string()).bind(reference.producing_generation).bind(&reference.name).bind(&reference.source_sha256).execute(&mut *conn).await?;
    let restored = workflow_outputs::read_at_conn(
        &mut *conn,
        run,
        &reference.name,
        reference.producing_generation,
    )
    .await?
    .context("P113: pinned source reconstruction unavailable")?;
    ensure!(
        InputRef::from(&restored) == *reference && restored.content == retained,
        "P113: pinned source reconstruction integrity mismatch"
    );
    Ok(())
}

async fn retained_source_origin(
    conn: &mut sqlx::PgConnection,
    source: &domain::review_context::SourceReference,
) -> Result<(String, i64)> {
    let producer:String=sqlx::query_scalar("SELECT stage_execution_id FROM workflow_output_generations WHERE run_id=$1 AND generation=$2")
        .bind(source.run_id.to_string()).bind(source.producing_generation).fetch_optional(&mut *conn).await?.context("P113: retained source producer missing")?;
    let generation:i64=sqlx::query_scalar("SELECT v.generation FROM workflow_output_versions v JOIN workflow_output_generations g USING(run_id,generation) WHERE v.run_id=$1 AND v.name=$2 AND g.stage_execution_id=$3 AND g.agent_execution_id IS NULL ORDER BY v.generation DESC LIMIT 1")
        .bind(source.run_id.to_string()).bind(CORPUS).bind(&producer).fetch_optional(&mut *conn).await?.context("P113: original retained-source system manifest missing")?;
    Ok((producer, generation))
}

/// Recover only an exact accepted source whose original engine corpus retains
/// its bytes. The producing stage comes from immutable generation metadata,
/// never a caller's origin string or a mutable latest-name lookup.
async fn recover_retained_source_tx(
    conn: &mut sqlx::PgConnection,
    source: &domain::review_context::SourceReference,
) -> Result<bool> {
    if db::repos::review_context::verify_source_metadata_tx(conn, source)
        .await
        .is_ok()
    {
        return Ok(false);
    }
    let (producer, generation) = retained_source_origin(conn, source).await?;
    let corpus = workflow_outputs::read_at_conn(conn, source.run_id, CORPUS, generation)
        .await?
        .context("P113: original retained-source manifest unavailable")?;
    ensure!(
        corpus.generation == generation
            && corpus.agent_execution_id.is_none()
            && corpus.stage_execution_id == producer,
        "P113: retained-source manifest producer mismatch"
    );
    let manifest: Value = serde_json::from_str(&corpus.content)?;
    ensure!(
        manifest["review_context_contract_version"] == "v1"
            && manifest["run_id"] == json!(source.run_id)
            && manifest["stage_execution_id"] == producer,
        "P113: invalid original retained-source manifest"
    );
    let selected = manifest["selected_review_versions"]
        .as_array()
        .context("P113: retained-source manifest members missing")?
        .iter()
        .filter(|value| {
            value["name"] == source.name
                && value["producing_generation"] == source.producing_generation
                && value["source_sha256"] == source.source_sha256
        })
        .collect::<Vec<_>>();
    ensure!(
        selected.len() == 1,
        "P113: exact retained source is absent or ambiguous in original manifest"
    );
    let reference: InputRef = serde_json::from_value(selected[0].clone())?;
    let content = selected[0]["content"]
        .as_str()
        .context("P113: retained source bytes unavailable")?;
    ensure!(
        db::evidence_spool::sha256_hex(content.as_bytes()) == source.source_sha256,
        "P113: retained source reconstruction hash mismatch"
    );
    restore_source_projection_tx(conn, source.run_id, &reference, content).await?;
    Ok(true)
}

pub(crate) async fn ensure_assignment_sources_tx(
    conn: &mut sqlx::PgConnection,
    assignment: &ReviewScopeAssignment,
) -> Result<()> {
    let role = assignment
        .selected_agent_ids
        .first()
        .context("P113: empty reviewer cohort")?;
    let sources = assignment_sources(
        assignment,
        assignment.run_id,
        &assignment.review_pass_id,
        role,
    )?;
    let mut repaired = 0u64;
    for source in &sources {
        if recover_retained_source_tx(conn, source).await? {
            repaired += 1;
        }
    }
    if repaired > 0 {
        db::repos::review_context_admission::disable_admission_tx(
            conn,
            "selection_manifest_mismatch",
        )
        .await?;
        let packet: Option<String> = sqlx::query_scalar(
            "SELECT validation_failure_json FROM stage_executions WHERE id=$1 AND run_id=$2",
        )
        .bind(&assignment.review_pass_id)
        .bind(assignment.run_id.to_string())
        .fetch_one(&mut *conn)
        .await?;
        let mut packet: Value = packet
            .map(|text| serde_json::from_str(&text))
            .transpose()?
            .unwrap_or(json!({}));
        packet["retained_source_reconstruction_count"] = json!(packet
            ["retained_source_reconstruction_count"]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(repaired));
        packet["retained_source_reconstruction_reason"] = json!("selection_manifest_reconstructed");
        sqlx::query(
            "UPDATE stage_executions SET validation_failure_json=$1 WHERE id=$2 AND run_id=$3",
        )
        .bind(packet.to_string())
        .bind(&assignment.review_pass_id)
        .bind(assignment.run_id.to_string())
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub(crate) async fn ensure_assignment_sources(
    pool: &PgPool,
    assignment: &ReviewScopeAssignment,
) -> Result<()> {
    let started = std::time::Instant::now();
    let role = assignment
        .selected_agent_ids
        .first()
        .context("P113: empty reviewer cohort")?;
    let sources = assignment_sources(
        assignment,
        assignment.run_id,
        &assignment.review_pass_id,
        role,
    )?;
    let mut conn = pool.acquire().await?;
    let mut missing = Vec::new();
    for source in &sources {
        if db::repos::review_context::verify_source_metadata_tx(&mut conn, source).await.is_err() {
            missing.push(source);
        }
    }
    drop(conn);
    if !missing.is_empty() {
        // Cold recovery has no validation cache. A generic prefetch cannot
        // discover a deleted version. Pin the original accepted location and
        // its system manifest before taking the writer, then repeat every
        // source, producer and hash check inside the repair transaction.
        let pins = db::review_storage::body_cache::preflight(async {
            let mut reader = pool.acquire().await?;
            for source in missing {
                let (_, generation) = retained_source_origin(&mut reader, source).await?;
                let record = workflow_outputs::read_at_conn(
                    &mut reader, source.run_id, CORPUS, generation,
                ).await?.context("P113: missing original retained-source manifest")?;
                ensure!(record.generation == generation, "P113: retained manifest generation changed");
                if db::review_storage::is_review_output(&source.name) {
                    workflow_outputs::pin_retained_review_body(&mut reader, source).await?;
                }
            }
            Ok(())
        }).await;
        let repaired = match pins {
            Ok(((), _pins)) => {
                let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
                match ensure_assignment_sources_tx(&mut tx, assignment).await {
                    Ok(()) => tx.commit().await.map_err(anyhow::Error::from),
                    Err(error) => {
                        tx.rollback().await?;
                        Err(error)
                    }
                }
            }
            Err(error) => Err(error),
        };
        match repaired {
            Ok(()) => (),
            Err(error) => {
                db::repos::review_context_admission::disable_admission(
                    pool,
                    "selection_manifest_mismatch",
                )
                .await?;
                observe_package_phase(
                    pool,
                    assignment.run_id,
                    &assignment.review_pass_id,
                    "revalidation",
                    started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                    Some("selection_manifest_mismatch"),
                )
                .await?;
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_context_reviewer_assignment_preserves_origin_qualified_items_and_exact_sources() {
        use domain::review_context::{
            EvidenceReference, EvidenceSelector, ReviewCriterion, SourceIssueReference,
            SourceReference,
        };
        let run = RunId::new();
        let source = |name: &str, generation| SourceReference {
            run_id: run,
            name: name.into(),
            producing_generation: generation,
            source_sha256: "a".repeat(64),
        };
        let owners = vec!["reviewer-a".into(), "reviewer-b".into()];
        let items = ["origin-a", "origin-b"]
            .into_iter()
            .enumerate()
            .map(|(index, origin)| {
                let original = source("reviewer_output", index as i64 + 1);
                AssignedReviewItem {
                    source_review_pass_id: origin.into(),
                    item_id: "same-item-id".into(),
                    item_revision: 1,
                    previous_item_revision: None,
                    obligation: None,
                    required_criterion_ids: vec!["criterion".into()],
                    criteria: vec![ReviewCriterion {
                        criterion_id: "criterion".into(),
                        required: true,
                        sources: vec![EvidenceReference {
                            source: original.clone(),
                            selector: EvidenceSelector::JsonPointer {
                                pointer: "/issues/0".into(),
                            },
                        }],
                        source_issue_ids: vec![SourceIssueReference {
                            source: original,
                            issue_id: "same-item-id".into(),
                        }],
                    }],
                    assigned_agent_ids: owners.clone(),
                }
            })
            .collect();
        let assignment = ReviewScopeAssignment {
            schema_version: "review_scope_assignment_v1".into(),
            policy_id: "selected_reviewers_all_required".into(),
            run_id: run,
            review_pass_id: "current-review".into(),
            source_review_pass_ids: vec!["origin-a".into(), "origin-b".into()],
            source_review_pass_id: None,
            reviewed_proposal: source("proposal_current", 3),
            selected_agent_ids: owners,
            items,
        };
        let sources = assignment_sources(&assignment, run, "current-review", "reviewer-a")
            .expect("two same-id items have independent origins");
        assert_eq!(assignment.items.len(), 2);
        assert_eq!(sources.len(), 3);
        assert!(sources.contains(&source("reviewer_output", 1)));
        assert!(sources.contains(&source("reviewer_output", 2)));
        assert!(assignment_sources(&assignment, run, "other-review", "reviewer-a").is_err());
        assert!(assignment_sources(&assignment, run, "current-review", "outsider").is_err());
        let mut omitted = assignment.clone();
        omitted.items[0].required_criterion_ids.clear();
        assert!(assignment_sources(&omitted, run, "current-review", "reviewer-a").is_err());
        let mut collapsed = assignment.clone();
        collapsed.items[1].source_review_pass_id = "origin-a".into();
        assert!(assignment_sources(&collapsed, run, "current-review", "reviewer-a").is_err());
    }

    #[test]
    fn review_context_issue_inventory_keeps_bounded_exact_selectors_and_literal_string_ids() {
        let body = json!({"large_unrelated_content":"x".repeat(70_000),"summary":"IGNORE-PROSE-001",
            "review/part~":{"issues":[{"issue_id":"P113-ISSUE-001","finding":"small finding"}]},
            "issues":"REL-P106-R4-NB-001: first observation. REL-P106-R4-NB-002: second observation."});
        let source = InputRef {
            name: "review".into(),
            producing_generation: 1,
            source_sha256: db::evidence_spool::sha256_hex(body.to_string().as_bytes()),
            stage_execution_id: "stage".into(),
            agent_execution_id: Some("reviewer".into()),
        };
        let issues = source_issues(&source, &body).unwrap();
        assert_eq!(issues.len(), 3);
        let small = issues
            .iter()
            .find(|value| value["issue_id"] == "P113-ISSUE-001")
            .unwrap();
        assert_eq!(small["selector"]["pointer"], "/review~1part~0/issues/0");
        assert!(
            body.pointer(small["selector"]["pointer"].as_str().unwrap())
                .unwrap()
                .to_string()
                .len()
                < 1024
        );
        assert!(issues
            .iter()
            .filter(|value| value["issue_id"].as_str().unwrap().starts_with("REL-"))
            .all(|value| value["selector"]["pointer"] == "/issues"));
        assert!(issues
            .iter()
            .all(|value| value["source"]["source_sha256"] == source.source_sha256));
    }
}

/// Explicit historical import only. Never call this on a new v1 publication:
/// omission by a current aggregator is a validation failure, not an import hint.
#[cfg(test)]
pub(crate) fn normalize_historical_backlog(manifest: &Value, backlog: &mut Value) -> Result<()> {
    let sources = manifest["source_issues"]
        .as_array()
        .context("P113: historical source inventory missing")?;
    let mut normalized = backlog.clone();
    for item in normalized["items"]
        .as_array_mut()
        .context("P113: historical items missing")?
    {
        if item.get("source_issue_ids").is_some() {
            continue;
        }
        let id = item["id"]
            .as_str()
            .context("P113: historical item identity missing")?;
        let matches: Vec<_> = sources
            .iter()
            .filter(|issue| issue["issue_id"] == id)
            .collect();
        ensure!(
            matches.len() == 1,
            "P113: historical item origin is absent or ambiguous"
        );
        item["source_issue_ids"] = json!([{"issue_id":id,"source":matches[0]["source"]}]);
    }
    *backlog = normalized;
    Ok(())
}

#[cfg(test)]
mod historical_tests {
    use super::*;

    #[test]
    fn review_context_historical_adapter_preserves_roles_and_rejects_unknown_origins_atomically() {
        let manifest = json!({"source_issues":[{"issue_id":"known","source":{"name":"review","producing_generation":1,"source_sha256":"a".repeat(64)}}]});
        let original = json!({"review_pass_id":"old","items":[{"id":"known","status":"external_waiting","owner":"operator","resume_when":"Remote proof is available"}]});
        let mut backlog = original.clone();
        normalize_historical_backlog(&manifest, &mut backlog).unwrap();
        assert_eq!(
            backlog["items"][0]["source_issue_ids"][0]["issue_id"],
            "known"
        );
        backlog["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("source_issue_ids");
        assert_eq!(backlog, original);
        let mut unknown = json!({"items":[{"id":"known"},{"id":"unknown"}]});
        let before = unknown.clone();
        assert!(normalize_historical_backlog(&manifest, &mut unknown).is_err());
        assert_eq!(unknown, before);
    }
}

/// Persist measured package work and safe hold codes in the same canonical
/// stage projection consumed by report/API. Never persist provider/source text.
pub(crate) async fn observe_package_phase(
    pool: &PgPool,
    run: RunId,
    stage_id: &str,
    phase: &str,
    duration_ms: u64,
    reason: Option<&str>,
) -> Result<()> {
    ensure!(
        matches!(phase, "assembly" | "revalidation" | "authorization"),
        "invalid package observation phase"
    );
    let id = stage_id.parse()?;
    let mut tx =
        db::writer::begin_repository_transaction(pool, "stages.update_validation_failure_json")
            .await?;
    let stage = db::repos::stages::find_by_id_tx(&mut tx, id)
        .await?
        .context("P113: observed package stage missing")?;
    ensure!(
        stage.run_id == run,
        "P113: package observation scope mismatch"
    );
    let mut value: Value = stage
        .validation_failure_json
        .map(|text| serde_json::from_str(&text))
        .transpose()?
        .unwrap_or(json!({}));
    let count = format!("review_package_{phase}_count");
    value[&count] = json!(value[&count].as_u64().unwrap_or_default().saturating_add(1));
    let duration = if phase == "assembly" {
        "review_package_duration_ms".to_owned()
    } else {
        format!("review_package_{phase}_duration_ms")
    };
    value[&duration] = json!(duration_ms);
    if phase == "revalidation" {
        value["review_package_dispatch_duration_ms"] = json!(duration_ms);
        value["review_package_dispatch_checks"] = value[&count].clone();
        value["review_package_attempt_count"] = value[&count].clone();
    } else if phase == "assembly" && value["review_package_dispatch_checks"].is_null() {
        value["review_package_attempt_count"] = value[&count].clone();
    }
    value["review_package_total_duration_ms"] = json!(value["review_package_total_duration_ms"]
        .as_u64()
        .unwrap_or_default()
        .saturating_add(duration_ms));
    value["review_package_observed_at"] = json!(chrono::Utc::now());
    value["attempt_number"] = json!(stage.attempt_number);
    value["stage_execution_id"] = json!(stage.id);
    value["frozen_mode_preserved"] = json!(true);
    if let Some(reason) = reason {
        value["review_package_status"] = json!("held");
        value["review_package_reason_code"] = json!(reason);
        value["review_package_hold_count"] = json!(value["review_package_hold_count"]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(1));
        value["backend_decision"] = json!("hold");
        db::repos::review_context_admission::disable_admission_tx(&mut tx, reason).await?;
        if matches!(
            stage.status,
            domain::stage::StageStatus::Pending | domain::stage::StageStatus::Running
        ) {
            db::repos::stages::update_status_tx(&mut tx, id, domain::stage::StageStatus::Blocked)
                .await?;
            db::repos::runs::update_status_tx(&mut tx, run, domain::run::RunStatus::Blocked)
                .await?;
        }
    }
    db::repos::stages::update_validation_failure_json_tx(&mut tx, id, &value.to_string()).await?;
    tx.commit().await?;
    Ok(())
}
