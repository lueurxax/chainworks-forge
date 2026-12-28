//! Immutable local authority for the assignment made at dynamic review fan-out.
use std::collections::{BTreeMap, BTreeSet};

use crate::{evidence_spool::sha256_hex, repos::workflow_outputs};
use anyhow::{ensure, Context, Result};
use domain::{
    ids::RunId,
    review_context::{ReviewItemRevision, ReviewerScopePlan},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

mod postgres;
pub(crate) use postgres::{verify_aggregator_retry, verify_retry};

/// Engine-owned pre-dispatch assignment. Every item is origin-qualified; a
/// latest backlog is never authority to discard an older accepted obligation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewScopeAssignment {
    pub schema_version: String,
    pub policy_id: String,
    pub run_id: RunId,
    pub review_pass_id: String,
    pub source_review_pass_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_review_pass_id: Option<String>,
    pub reviewed_proposal: domain::review_context::SourceReference,
    pub selected_agent_ids: Vec<String>,
    pub items: Vec<AssignedReviewItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AssignedReviewItem {
    pub source_review_pass_id: String,
    pub item_id: String,
    pub item_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_item_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obligation: Option<domain::review_context::ReviewObligation>,
    pub required_criterion_ids: Vec<String>,
    pub criteria: Vec<domain::review_context::ReviewCriterion>,
    pub assigned_agent_ids: Vec<String>,
}

pub fn assignment_sources(
    assignment: &ReviewScopeAssignment,
    run: RunId,
    stage: &str,
    role: &str,
) -> Result<Vec<domain::review_context::SourceReference>> {
    ensure!(
        assignment.schema_version == "review_scope_assignment_v1"
            && assignment.policy_id == "selected_reviewers_all_required"
            && assignment.run_id == run
            && assignment.review_pass_id == stage
            && assignment.selected_agent_ids.iter().any(|id| id == role),
        "P113: reviewer assignment scope mismatch"
    );
    let origins: BTreeSet<_> = assignment.source_review_pass_ids.iter().collect();
    ensure!(
        origins.len() == assignment.source_review_pass_ids.len()
            && origins.iter().all(|id| !id.is_empty()),
        "P113: invalid retained origins"
    );
    ensure!(
        assignment.source_review_pass_id
            == if assignment.source_review_pass_ids.len() == 1 {
                assignment.source_review_pass_ids.first().cloned()
            } else {
                None
            },
        "P113: ambiguous assignment compatibility origin"
    );
    let mut sources = BTreeMap::new();
    let mut add = |source: &domain::review_context::SourceReference| -> Result<()> {
        source.validate()?;
        ensure!(source.run_id == run, "P113: foreign retained source");
        let key = (source.name.clone(), source.producing_generation);
        if let Some(previous) = sources.insert(key, source.clone()) {
            ensure!(
                previous == *source,
                "P113: conflicting retained source identity"
            );
        }
        Ok(())
    };
    add(&assignment.reviewed_proposal)?;
    let mut identities = BTreeSet::new();
    for item in &assignment.items {
        ensure!(
            origins.contains(&item.source_review_pass_id)
                && identities.insert((
                    &item.source_review_pass_id,
                    &item.item_id,
                    item.item_revision
                ))
                && item.assigned_agent_ids == assignment.selected_agent_ids,
            "P113: invalid origin-qualified item assignment"
        );
        ensure!(
            item.required_criterion_ids
                == item
                    .criteria
                    .iter()
                    .filter(|criterion| criterion.required)
                    .map(|criterion| criterion.criterion_id.clone())
                    .collect::<Vec<_>>(),
            "P113: required criterion assignment mismatch"
        );
        for criterion in &item.criteria {
            for evidence in &criterion.sources {
                add(&evidence.source)?;
            }
            for issue in &criterion.source_issue_ids {
                add(&issue.source)?;
            }
        }
    }
    Ok(sources.into_values().collect())
}

pub const INLINE: &str = "p113_reviewer_assignment";
pub const REFERENCE: &str = "reviewer_assignment_ref";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerAssignmentReference {
    pub run_id: RunId,
    pub review_pass_id: String,
    pub frontier: i64,
    pub source_work_item_id: String,
    pub role_id: String,
    pub sha256: String,
}

fn field<'a>(payload: &'a Value, key: &str) -> Result<&'a str> {
    payload[key]
        .as_str()
        .context("missing reviewer work identity")
}

fn validate_prompt(prompt: &str, body: &ReviewScopeAssignment) -> Result<()> {
    let line = format!(
        "P113 independent review assignment: {}",
        serde_json::to_string(body)?
    );
    let mut found = prompt
        .lines()
        .filter(|s| s.starts_with("P113 independent review assignment: "));
    ensure!(
        found.next() == Some(line.as_str()) && found.next().is_none(),
        "reviewer assignment prompt mismatch"
    );
    Ok(())
}

fn reference_for_body(
    work_id: &str,
    role: &str,
    frontier: i64,
    assignment: &ReviewScopeAssignment,
    canonical_body: &str,
) -> ReviewerAssignmentReference {
    ReviewerAssignmentReference {
        run_id: assignment.run_id,
        review_pass_id: assignment.review_pass_id.clone(),
        frontier,
        source_work_item_id: work_id.into(),
        role_id: role.into(),
        sha256: sha256_hex(canonical_body.as_bytes()),
    }
}

pub async fn intern_assignment_tx(
    conn: &mut PgConnection,
    work_id: &str,
    role: &str,
    frontier: i64,
    assignment: &ReviewScopeAssignment,
) -> Result<ReviewerAssignmentReference> {
    let body = serde_json::to_value(assignment)?.to_string();
    let reference = reference_for_body(work_id, role, frontier, assignment, &body);
    let inserted = sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS review_pass_id, ($3)::bigint AS frontier, ($4)::text AS sha256, ($5)::text AS body_json
)
INSERT INTO review_assignment_bodies (run_id,review_pass_id,frontier,sha256,body_json)
    SELECT excluded.run_id,excluded.review_pass_id,excluded.frontier,excluded.sha256,excluded.body_json FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_assignment_bodies WHERE (review_assignment_bodies.run_id=excluded.run_id AND review_assignment_bodies.review_pass_id=excluded.review_pass_id AND review_assignment_bodies.frontier=excluded.frontier AND review_assignment_bodies.sha256=excluded.sha256) OR (review_assignment_bodies.run_id=excluded.run_id AND review_assignment_bodies.review_pass_id=excluded.review_pass_id AND review_assignment_bodies.frontier=excluded.frontier))",
    )
    .bind(reference.run_id.to_string())
    .bind(&reference.review_pass_id)
    .bind(frontier)
    .bind(&reference.sha256)
    .bind(&body)
    .execute(&mut *conn)
    .await?;
    if inserted.rows_affected() == 0 {
        let exact:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_assignment_bodies WHERE run_id=$1 AND review_pass_id=$2 AND frontier=$3 AND sha256=$4 AND body_json=$5)")
            .bind(reference.run_id.to_string()).bind(&reference.review_pass_id).bind(frontier)
            .bind(&reference.sha256).bind(&body).fetch_one(&mut *conn).await?;
        ensure!(exact, "immutable reviewer assignment conflict");
    }
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS source_work_item_id, ($2)::text AS run_id, ($3)::text AS review_pass_id, ($4)::bigint AS frontier, ($5)::text AS role_id, ($6)::text AS sha256
)
INSERT INTO review_assignment_bindings (source_work_item_id,run_id,review_pass_id,frontier,role_id,sha256)
    SELECT excluded.source_work_item_id,excluded.run_id,excluded.review_pass_id,excluded.frontier,excluded.role_id,excluded.sha256 FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_assignment_bindings WHERE (review_assignment_bindings.source_work_item_id=excluded.source_work_item_id))",
    )
    .bind(work_id)
    .bind(reference.run_id.to_string())
    .bind(&reference.review_pass_id)
    .bind(frontier)
    .bind(role)
    .bind(&reference.sha256)
    .execute(&mut *conn)
    .await?;
    ensure!(
        stored_body(conn, &reference).await? == body,
        "immutable reviewer assignment conflict"
    );
    Ok(reference)
}

async fn stored_body(
    conn: &mut PgConnection,
    r: &ReviewerAssignmentReference,
) -> Result<String> {
    let value: String = sqlx::query_scalar("SELECT b.body_json FROM review_assignment_bindings a
        JOIN review_assignment_bodies b USING(run_id,review_pass_id,frontier,sha256)
        WHERE a.source_work_item_id=$1 AND a.run_id=$2 AND a.review_pass_id=$3 AND a.frontier=$4 AND a.role_id=$5 AND a.sha256=$6")
        .bind(&r.source_work_item_id).bind(r.run_id.to_string()).bind(&r.review_pass_id)
        .bind(r.frontier).bind(&r.role_id).bind(&r.sha256)
        .fetch_optional(&mut *conn).await?.context("reviewer assignment unavailable")?;
    ensure!(
        sha256_hex(value.as_bytes()) == r.sha256,
        "reviewer assignment unavailable"
    );
    Ok(value)
}

fn check_work(payload: &Value, run: RunId, role: &str, frontier: i64) -> Result<()> {
    ensure!(
        payload["run_id"] == serde_json::json!(run)
            && payload["agent_id"] == role
            && payload["task_name"] == format!("dynamic_review_{role}")
            && payload["p060_input_generation"].as_i64() == Some(frontier),
        "reviewer work scope mismatch"
    );
    Ok(())
}

// Every hop is tied to the retry authority created in the same transaction as
// the target stage; the editable source_work_item_id alone never proves descent.
async fn original_work(
    conn: &mut PgConnection,
    run: RunId,
    work_id: &str,
    payload: &Value,
    role: &str,
    frontier: i64,
) -> Result<(String, Value)> {
    let mut id = work_id.to_string();
    let mut current = payload.clone();
    let mut visited = BTreeSet::new();
    loop {
        check_work(&current, run, role, frontier)?;
        ensure!(
            [
                "p060_input_record",
                "p060_plan_hash",
                "p060_binding_id",
                "stage_id"
            ]
            .iter()
            .all(|key| current[*key] == payload[*key]),
            "reviewer retry selection mismatch"
        );
        ensure!(visited.insert(id.clone()), "cyclic reviewer retry lineage");
        let Some(retry) = current.get("targeted_retry") else {
            return Ok((id, current));
        };
        let row: Option<(String, Vec<u8>)> = sqlx::query_as("SELECT w.id,convert_to(w.payload_json,'UTF8')
            FROM retry_stage_execution_authorities a JOIN work_items w ON w.run_id=a.run_id
            JOIN agent_executions e ON e.id=a.source_agent_execution_id
            JOIN stage_executions t ON t.id=a.target_stage_execution_id AND t.run_id=a.run_id AND t.stage_id=a.stage_id
            JOIN stage_executions s ON s.id=e.stage_execution_id AND s.run_id=a.run_id AND s.stage_id=a.stage_id
            WHERE a.id=$1 AND a.target_stage_execution_id=$2 AND a.run_id=$3 AND a.entry_kind='targeted_agent_retry'
              AND a.source_invoke_work_item_id=$4 AND w.kind='invoke_agent' AND w.id=$5 AND e.id=$6 AND e.stage_execution_id=$7
              AND e.agent_id=$8 AND EXISTS(
                  SELECT 1 FROM artifact_source_generation_claims c WHERE c.run_id=a.run_id
                    AND c.source_work_item_id=w.id AND c.agent_execution_id=e.id AND c.stage_execution_id=s.id
                    AND c.owner_kind='stage_execution' AND c.owner_id=s.id)")
            .bind(field(retry,"retry_authority_id")?).bind(field(&current,"stage_execution_id")?).bind(run.to_string())
            .bind(&id).bind(field(retry,"source_work_item_id")?).bind(field(retry,"source_agent_execution_id")?)
            .bind(field(retry,"source_stage_execution_id")?).bind(role).fetch_optional(&mut *conn).await?;
        let (source, bytes) = row.context("reviewer retry lineage unavailable")?;
        let parent: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            field(&parent, "stage_execution_id")? == field(retry, "source_stage_execution_id")?,
            "reviewer retry lineage unavailable"
        );
        id = source;
        current = parent;
    }
}

/// The routed reviewer work that a completed review descends from.
pub struct RoutedWork {
    pub id: String,
    pub payload: Value,
    /// The attempt that completed the review, after any targeted retries.
    pub stage_execution_id: String,
}

pub async fn routed_work_conn(
    conn: &mut PgConnection,
    run: RunId,
    execution: &str,
) -> Result<RoutedWork> {
    let (id, payload, stage_execution_id, role): (String, String, String, String) = sqlx::query_as(
        "SELECT w.id,w.payload_json,a.stage_execution_id,a.agent_id
             FROM agent_executions a JOIN work_items w
               ON forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=a.id
             WHERE a.id=$1 AND a.status='completed'
               AND w.run_id=$2 AND w.kind='invoke_agent' AND w.status='completed'",
    )
    .bind(execution)
    .bind(run.to_string())
    .fetch_optional(&mut *conn)
    .await?
    .context("no completed reviewer work")?;
    let payload: Value = serde_json::from_str(&payload)?;
    let frontier = payload["p060_input_generation"]
        .as_i64()
        .context("missing reviewer frontier")?;
    ensure!(
        field(&payload, "stage_execution_id")? == stage_execution_id,
        "reviewer work scope mismatch"
    );
    let (id, payload) = original_work(conn, run, &id, &payload, &role, frontier).await?;
    Ok(RoutedWork {
        id,
        payload,
        stage_execution_id,
    })
}

/// Select the original attempt's materializations before inspecting any work
/// payload. Invalid member data is missing cohort evidence for this attempt.
async fn validate_materialized_cohort(
    conn: &mut PgConnection,
    run: RunId,
    work_id: &str,
    p: &Value,
    frontier: i64,
    selected: &[String],
) -> Result<()> {
    #[derive(Deserialize)]
    struct Member {
        task_index: usize,
        agent_id: String,
        stage_execution_id: String,
        p060_input_generation: i64,
        p060_input_record: String,
        p060_binding_id: String,
        p060_plan_hash: String,
    }
    let pass = field(p, "stage_execution_id")?;
    let plan = field(p, "p060_plan_hash")?;
    let selector = field(p, "p060_input_record")?;
    let role = field(p, "agent_id")?;
    let members: Vec<(String, String, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT m.agent_execution_id,m.binding_id,convert_to(w.payload_json,'UTF8')
         FROM dynamic_materialization_records m
         JOIN stage_executions s ON s.id=$1 AND s.run_id=m.run_id AND s.stage_id=m.stage_id
         LEFT JOIN work_items w ON w.id=m.agent_execution_id AND w.run_id=m.run_id AND w.kind='invoke_agent'
         WHERE m.run_id=$2 AND m.stage_id=$3 AND m.attempt_id=s.iteration*1000000+s.attempt_number
           AND m.phase_id='dynamic_parallel' AND m.plan_hash=$4 LIMIT $5")
        .bind(pass).bind(run.to_string()).bind(field(p,"stage_id")?).bind(plan)
        .bind(i64::try_from(selected.len())? + 1).fetch_all(&mut *conn).await?;
    ensure!(members.len() == selected.len(), "reviewer cohort mismatch");
    let mut positions = BTreeSet::new();
    let mut includes_work = false;
    for (id, binding, bytes) in members {
        let bytes = bytes.context("missing materialized reviewer work")?;
        // Only deserialize cohort evidence, but validate UTF-8 for the whole
        // work item, including the fields that the typed reader skips.
        let member: Member = serde_json::from_str(std::str::from_utf8(&bytes)?)?;
        let index = member.task_index;
        ensure!(
            positions.insert(index)
                && selected.get(index) == Some(&member.agent_id)
                && id == format!("p060-dynamic:{pass}:{plan}:{index}")
                && member.stage_execution_id == pass
                && member.p060_input_generation == frontier
                && member.p060_input_record == selector
                && member.p060_plan_hash == plan
                && binding == format!("bind-{}", member.agent_id)
                && member.p060_binding_id == binding,
            "reviewer cohort mismatch"
        );
        includes_work |= id == work_id && role == member.agent_id;
    }
    ensure!(includes_work, "reviewer work missing from cohort");
    Ok(())
}

async fn validate_legacy(
    conn: &mut PgConnection,
    run: RunId,
    work_id: &str,
    p: &Value,
    frontier: i64,
    body: &ReviewScopeAssignment,
) -> Result<()> {
    let pass = field(p, "stage_execution_id")?;
    let role = field(p, "agent_id")?;
    assignment_sources(body, run, pass, role)?;
    let selector = field(p, "p060_input_record")?;
    let selection = workflow_outputs::read_at_metadata_conn(conn, run, selector, frontier)
        .await?
        .context("missing original reviewer selection")?;
    ensure!(
        selection.generation == frontier
            && selection.agent_execution_id.is_none()
            && selection.stage_execution_id == pass
            && selection.inputs == ["proposal_current"],
        "reviewer selection identity mismatch"
    );
    // The router, its receipt, the content-addressed selection version and
    // the artifact index were committed together. Older receipts have no
    // stage-execution UUID. Admit only the unique paired routing execution
    // in this generation's publication window and original stage lifetime.
    let fingerprint = workflow_outputs::publication_fingerprint(
        run,
        pass,
        None,
        selection.base_generation,
        &BTreeSet::from(["proposal_current"]),
        &BTreeMap::from([(selector, selection.sha256.clone())]),
    )?;
    let corroborated: bool = sqlx::query_scalar(
        "SELECT count(*)=1 AND max(r.plan_hash)=$1 FROM workflow_output_generations g
         JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
         JOIN runs run ON run.id=g.run_id JOIN forge.entries(run.workflow_snapshot_json,'$.states') frozen ON frozen.key=s.stage_id
         JOIN routing_receipts r ON r.run_id=s.run_id AND r.stage_id=s.stage_id AND r.attempt_id=s.attempt_number
         JOIN system_executions x ON x.id=r.system_execution_id AND x.receipt_id=r.receipt_id
            AND x.run_id=r.run_id AND x.stage_id=r.stage_id AND x.attempt_id=r.attempt_id AND x.plan_hash=r.plan_hash
         WHERE g.run_id=$2 AND g.generation=$3 AND g.stage_execution_id=$4 AND g.idempotency_key=$5 AND g.request_hash=$6
           AND forge.field(frozen.value,'$.run.dynamic_parallel.selector_artifact')=$7
           AND x.task_type=forge.field(frozen.value,'$.run.system_task.task_type')
           AND x.status='succeeded' AND r.status='succeeded'
           AND r.created_at=x.started_at AND x.completed_at=r.created_at
           AND r.created_at BETWEEN s.started_at AND g.created_at
           AND (s.completed_at IS NULL OR g.created_at<=s.completed_at)
           AND NOT EXISTS(SELECT 1 FROM workflow_output_generations prior WHERE prior.run_id=g.run_id
               AND prior.generation=g.generation-1 AND prior.created_at>=x.started_at)
           AND NOT EXISTS(SELECT 1 FROM stage_executions other WHERE other.run_id=s.run_id AND other.stage_id=s.stage_id
               AND other.attempt_number=s.attempt_number AND other.id!=s.id AND other.started_at<=x.started_at
               AND (other.completed_at IS NULL OR other.completed_at>=x.started_at))
           AND EXISTS(SELECT 1 FROM artifacts a WHERE a.run_id=g.run_id AND a.stage_id=s.stage_id AND a.name=$8
               AND a.contract_id='agent_selection_plan_v1' AND a.agent_id='system' AND a.agent_execution_id IS NULL
               AND a.checksum_sha256=$9 AND a.file_path='chainworks://runs/'||g.run_id||'/workflow-outputs/'||g.generation||'/'||a.name)",
    )
    .bind(field(p,"p060_plan_hash")?).bind(run.to_string()).bind(frontier).bind(pass)
    .bind(format!("p060:{pass}:{selector}")).bind(fingerprint).bind(selector).bind(selector)
    .bind(&selection.sha256).fetch_one(&mut *conn).await?;
    ensure!(corroborated, "original routing publication mismatch");
    let proposal = workflow_outputs::read_at_metadata_conn(conn, run, "proposal_current", frontier)
        .await?
        .context("missing reviewed proposal")?;
    ensure!(
        proposal.name == body.reviewed_proposal.name
            && proposal.generation == body.reviewed_proposal.producing_generation
            && proposal.sha256 == body.reviewed_proposal.source_sha256,
        "reviewed proposal mismatch"
    );
    validate_materialized_cohort(conn, run, work_id, p, frontier, &body.selected_agent_ids).await?;
    validate_prompt(field(p, "prompt")?, body)?;
    // Reconstruct the historical set at the queued selection frontier. Later
    // mutable review_context_heads are irrelevant, including for empty origins.
    let plans: Vec<String> = sqlx::query_scalar("WITH history AS (
        SELECT p.payload_json,ROW_NUMBER() OVER (PARTITION BY p.source_review_pass_id ORDER BY g.generation DESC) AS position
        FROM review_scope_plans p JOIN workflow_output_generations g ON g.run_id=p.run_id
        JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation
        WHERE p.run_id=$1 AND g.generation<=$2 AND
        ((p.review_pass_id='accepted:'||g.stage_execution_id AND v.name='score_lift_backlog') OR
         (p.review_pass_id=g.stage_execution_id AND v.name='review_corpus_bundle_v2')))
        SELECT payload_json FROM history WHERE position=1 ORDER BY forge.field(payload_json,'$.source_review_pass_id')")
        .bind(run.to_string()).bind(frontier).fetch_all(&mut *conn).await?;
    let mut expected = Vec::new();
    let mut origins = Vec::new();
    for plan in plans {
        let plan: ReviewerScopePlan = serde_json::from_str(&plan)?;
        origins.push(plan.source_review_pass_id);
        expected.extend(plan.items);
    }
    ensure!(
        origins == body.source_review_pass_ids && expected.len() == body.items.len(),
        "historical reviewer scope mismatch"
    );
    for (item, expected) in body.items.iter().zip(expected) {
        let revision = ReviewItemRevision {
            run_id: run,
            source_review_pass_id: item.source_review_pass_id.clone(),
            item_id: item.item_id.clone(),
            item_revision: item.item_revision,
            previous_item_revision: item.previous_item_revision,
            obligation: item.obligation.clone(),
            criteria: item.criteria.clone(),
        };
        let stored: String=sqlx::query_scalar("SELECT payload_json FROM review_item_revisions WHERE run_id=$1 AND source_review_pass_id=$2 AND item_id=$3 AND item_revision=$4")
            .bind(run.to_string()).bind(&item.source_review_pass_id).bind(&item.item_id).bind(item.item_revision)
            .fetch_optional(&mut *conn).await?.context("missing retained reviewer revision")?;
        ensure!(
            expected == revision
                && serde_json::from_str::<ReviewItemRevision>(&stored)? == revision,
            "historical reviewer revision mismatch"
        );
    }
    Ok(())
}

pub async fn resolve_assignment_conn(
    conn: &mut PgConnection,
    run: RunId,
    work_id: &str,
    payload: &Value,
) -> Result<ReviewScopeAssignment> {
    Ok(resolve_for_dispatch_conn(conn, run, work_id, payload)
        .await?
        .0)
}

/// The optional reference identifies the original legacy row to convert only
/// after dispatch has independently verified or repaired every retained source.
pub async fn resolve_for_dispatch_conn(
    conn: &mut PgConnection,
    run: RunId,
    work_id: &str,
    payload: &Value,
) -> Result<(ReviewScopeAssignment, Option<ReviewerAssignmentReference>)> {
    let role = field(payload, "agent_id")?;
    let frontier = payload["p060_input_generation"]
        .as_i64()
        .context("missing reviewer frontier")?;
    let (origin, original) = original_work(conn, run, work_id, payload, role, frontier).await?;
    let pass = field(&original, "stage_execution_id")?;
    let mut legacy_origin = None;
    let body = match (payload.get(REFERENCE), payload.get(INLINE)) {
        (Some(value), None) => {
            let r: ReviewerAssignmentReference = serde_json::from_value(value.clone())?;
            ensure!(
                r.run_id == run
                    && r.review_pass_id == pass
                    && r.source_work_item_id == origin
                    && r.role_id == role
                    && r.frontier == frontier,
                "reviewer assignment unavailable"
            );
            if let Some(inline) = original.get(INLINE) {
                ensure!(
                    work_id != origin && original.get(REFERENCE).is_none(),
                    "invalid original reviewer work"
                );
                let body: ReviewScopeAssignment = serde_json::from_value(inline.clone())?;
                let canonical = inline.to_string();
                ensure!(
                    serde_json::to_value(&body)? == *inline
                        && sha256_hex(canonical.as_bytes()) == r.sha256,
                    "retry reviewer assignment mismatch"
                );
                validate_legacy(conn, run, &origin, &original, frontier, &body).await?;
                // A stale inline origin can coexist with a previously interned binding.
                // Existing canonical evidence must still agree with the historical row.
                let conflicting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_assignment_bodies
                    WHERE run_id=$1 AND review_pass_id=$2 AND frontier=$3 AND (sha256!=$4 OR body_json!=$5))")
                    .bind(run.to_string()).bind(pass).bind(frontier).bind(&r.sha256).bind(&canonical)
                    .fetch_one(&mut *conn).await?;
                ensure!(!conflicting, "immutable reviewer assignment conflict");
                let bound: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_assignment_bindings WHERE source_work_item_id=$1)")
                    .bind(&origin).fetch_one(&mut *conn).await?;
                if bound {
                    ensure!(
                        stored_body(conn, &r).await? == canonical,
                        "immutable reviewer assignment conflict"
                    );
                }
                legacy_origin = Some(r);
                body
            } else {
                ensure!(
                    original.get(REFERENCE) == Some(value),
                    "reviewer assignment unavailable"
                );
                serde_json::from_str(&stored_body(conn, &r).await?)?
            }
        }
        (None, Some(value)) => {
            let body: ReviewScopeAssignment = serde_json::from_value(value.clone())?;
            ensure!(
                serde_json::to_value(&body)? == *value,
                "unsupported historical reviewer assignment"
            );
            if let Some(value) = original.get(REFERENCE) {
                let r: ReviewerAssignmentReference = serde_json::from_value(value.clone())?;
                ensure!(
                    r.run_id == run
                        && r.review_pass_id == pass
                        && r.source_work_item_id == origin
                        && r.role_id == role
                        && r.frontier == frontier
                        && serde_json::from_str::<ReviewScopeAssignment>(
                            &stored_body(conn, &r).await?
                        )? == body,
                    "retry reviewer assignment mismatch"
                );
            } else {
                ensure!(
                    original.get(INLINE) == Some(value),
                    "retry reviewer assignment mismatch"
                );
                validate_legacy(conn, run, &origin, &original, frontier, &body).await?;
            }
            body
        }
        _ => anyhow::bail!("reviewer assignment unavailable"),
    };
    assignment_sources(&body, run, pass, role)?;
    validate_prompt(field(payload, "prompt")?, &body)?;
    Ok((body, legacy_origin))
}

/// Convert an old targeted retry (including a retry cloned just before a
/// migration batch) without changing its prompt or inventing a new pass.
pub async fn normalize_retry_payload_tx(
    conn: &mut PgConnection,
    run: RunId,
    id: &str,
    p: &mut Value,
) -> Result<()> {
    convert_legacy_assignment(conn, run, id, p, Conversion::RetryEnqueue).await
}

#[derive(PartialEq)]
enum Conversion {
    Backfill,
    RetryEnqueue,
}

async fn convert_legacy_assignment(
    conn: &mut PgConnection,
    run: RunId,
    id: &str,
    p: &mut Value,
    conversion: Conversion,
) -> Result<()> {
    let assignment = resolve_assignment_conn(conn, run, id, p).await?;
    let role = field(p, "agent_id")?;
    let frontier = p["p060_input_generation"]
        .as_i64()
        .context("missing reviewer frontier")?;
    let (origin, original) = original_work(conn, run, id, p, role, frontier).await?;
    let existing = original
        .get(REFERENCE)
        .filter(|_| conversion == Conversion::RetryEnqueue);
    let reference = if let Some(value) = existing {
        // The resolver already compared the supplied legacy body with this exact binding.
        value.clone()
    } else {
        let mut missing = false;
        for source in assignment_sources(&assignment, run, &assignment.review_pass_id, role)? {
            if let Err(error) = super::validation::verify_source_metadata_tx(conn, &source).await {
                if conversion == Conversion::RetryEnqueue
                    && matches!(
                        error.downcast_ref::<domain::review_context::ReviewContextError>(),
                        Some(domain::review_context::ReviewContextError::NotFound)
                    )
                {
                    missing = true;
                } else {
                    return Err(error);
                }
            }
        }
        if missing {
            // The verified origin retains the only legacy body. This same key
            // and digest also resolve after its canonical binding is installed.
            let canonical = serde_json::to_value(&assignment)?.to_string();
            serde_json::to_value(reference_for_body(
                &origin,
                role,
                frontier,
                &assignment,
                &canonical,
            ))?
        } else {
            serde_json::to_value(
                intern_assignment_tx(conn, &origin, role, frontier, &assignment).await?,
            )?
        }
    };
    p.as_object_mut()
        .context("invalid reviewer payload")?
        .remove(INLINE);
    p[REFERENCE] = reference;
    Ok(())
}

/// Finish one proven origin after source reconstruction. The durable batch
/// cursor may already be past this work. Re-read its current bytes and source
/// facts under the writer barrier before switching it and clearing its issue.
pub async fn normalize_repaired_origin(
    pool: &PgPool,
    reference: &ReviewerAssignmentReference,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "review_context.normalize_queued_assignments",
    )
    .await?;
    crate::repos::review_source_access::require_source_production(&mut tx).await?;
    let id = &reference.source_work_item_id;
    let (old,status): (Vec<u8>,String) = sqlx::query_as("SELECT convert_to(payload_json,'UTF8'),status FROM work_items WHERE id=$1 AND run_id=$2 AND kind='invoke_agent'")
        .bind(id).bind(reference.run_id.to_string()).fetch_one(&mut **tx).await?;
    let mut payload: Value = serde_json::from_slice(&old)?;
    let expected = serde_json::to_value(reference)?;
    ensure!(
        payload.get("targeted_retry").is_none(),
        "invalid original reviewer work"
    );
    if payload.get(INLINE).is_some() {
        convert_legacy_assignment(
            &mut tx,
            reference.run_id,
            id,
            &mut payload,
            Conversion::Backfill,
        )
        .await?;
        ensure!(
            payload.get(REFERENCE) == Some(&expected),
            "repaired reviewer assignment mismatch"
        );
        replace_legacy_payload(&mut tx, id, &status, &old, &payload).await?;
    } else {
        ensure!(
            payload.get(REFERENCE) == Some(&expected),
            "repaired reviewer assignment mismatch"
        );
        stored_body(&mut tx, reference).await?;
    }
    sqlx::query("DELETE FROM review_assignment_normalization_issues WHERE work_item_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn replace_legacy_payload(
    conn: &mut PgConnection,
    id: &str,
    status: &str,
    old: &[u8],
    payload: &Value,
) -> Result<()> {
    let count = sqlx::query(
        "UPDATE work_items SET payload_json=$1 WHERE id=$2 AND status=$3 AND convert_to(payload_json,'UTF8')=$4",
    )
    .bind(payload.to_string())
    .bind(id)
    .bind(status)
    .bind(old)
    .execute(conn)
    .await?
    .rows_affected();
    ensure!(count == 1, "reviewer queue changed");
    Ok(())
}

#[derive(Debug, Default)]
pub struct NormalizationProgress {
    pub scanned: u64,
    pub normalized: u64,
    pub retained: u64,
    pub done: bool,
}

pub async fn normalize_queued_assignments(
    pool: &PgPool,
    limit: u32,
) -> Result<NormalizationProgress> {
    ensure!(limit > 0, "empty normalization batch");
    let mut progress = NormalizationProgress::default();
    // Quarantined stores serve historical reads only, even when called with a
    // migration pool that has not installed the runtime connection's guards.
    if crate::repos::review_source_access::store_quarantined(pool).await? {
        progress.done = true;
        return Ok(progress);
    }
    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items WHERE rowid>(SELECT last_rowid FROM review_assignment_normalization_state WHERE singleton=1))")
        .fetch_one(pool).await?;
    if !pending {
        progress.done = true;
        return Ok(progress);
    }
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "review_context.normalize_queued_assignments",
    )
    .await?;
    crate::repos::review_source_access::require_source_production(&mut tx).await?;
    let rows: Vec<(i64,String,Option<String>,String,String,Vec<u8>)> = sqlx::query_as(
        "SELECT rowid,id,run_id,kind,status,convert_to(payload_json,'UTF8') FROM work_items
         WHERE rowid>(SELECT last_rowid FROM review_assignment_normalization_state WHERE singleton=1) ORDER BY rowid LIMIT $1")
        .bind(i64::from(limit.min(256))).fetch_all(&mut **tx).await?;
    use sqlx::Acquire;
    let last = rows.last().map(|row| row.0);
    for (_, id, run, kind, status, old) in rows {
        progress.scanned += 1;
        if kind == "invoke_agent" {
            // SQLite TEXT affinity permits malformed bytes. Decode inside this
            // row's failure boundary and hash the original bytes for diagnosis.
            let decoded = serde_json::from_slice::<Value>(&old);
            if decoded
                .as_ref()
                .is_ok_and(|payload| payload.get(INLINE).is_none())
            {
                continue;
            }
            let mut savepoint = tx.begin().await?;
            let result: Result<()> = async {
                let mut p = decoded?;
                convert_legacy_assignment(
                    &mut savepoint,
                    run.context("missing reviewer work run")?.parse()?,
                    &id,
                    &mut p,
                    Conversion::Backfill,
                )
                .await?;
                replace_legacy_payload(&mut savepoint, &id, &status, &old, &p).await?;
                progress.normalized += 1;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => savepoint.commit().await?,
                Err(error) => {
                    savepoint.rollback().await?;
                    if error.is::<sqlx::Error>() {
                        return Err(error);
                    }
                    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS work_item_id, ($2)::text AS payload_sha256, ('historical_assignment_mismatch')::text AS reason
), changed AS (
    UPDATE review_assignment_normalization_issues SET payload_sha256=excluded.payload_sha256, reason=excluded.reason
    FROM proposed excluded WHERE (review_assignment_normalization_issues.work_item_id=excluded.work_item_id) RETURNING 1
), added AS (
    INSERT INTO review_assignment_normalization_issues (work_item_id,payload_sha256,reason)
    SELECT excluded.work_item_id,excluded.payload_sha256,excluded.reason FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_assignment_normalization_issues WHERE (review_assignment_normalization_issues.work_item_id=excluded.work_item_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
                        .bind(&id).bind(sha256_hex(&old)).execute(&mut **tx).await?;
                    progress.retained += 1;
                }
            }
        }
    }
    if let Some(last) = last {
        sqlx::query(
            "UPDATE review_assignment_normalization_state SET last_rowid=$1 WHERE singleton=1",
        )
        .bind(last)
        .execute(&mut **tx)
        .await?;
    }
    progress.done = progress.scanned < u64::from(limit.min(256));
    tx.commit().await?;
    Ok(progress)
}
