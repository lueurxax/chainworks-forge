//! Runtime P113 parity observations. Expected obligations come from accepted
//! records; delivered obligations come from the actual ACP input bytes. Neither
//! projection is accepted from a tool caller or a provider.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use db::repos::{review_context, review_context_admission as admission, workflow_outputs};
use domain::{ids::RunId, review_context::*};
use serde_json::{json, Value};
use sqlx::{Connection, SqliteConnection, SqlitePool};

use crate::review_context_handoff::{WriterHandoff, CORPUS};

const REQUIRED: [&str; 7] = [
    "idea_brief",
    "proposal_current",
    "proposal_review_summary",
    CORPUS,
    "score_lift_backlog",
    "proposal_fact_digest",
    "run_state",
];

/// Observe only a v1 refinement delivery. A failed result is committed before
/// returning the dispatch hold; existing frozen runs are never downgraded.
pub(crate) async fn observe_delivery(
    pool: &SqlitePool,
    request: &acp::ExecutionRequest,
    payload: &Value,
    access_verified: bool,
) -> Result<Option<admission::ShadowResult>> {
    if payload["task_name"].as_str() != Some("refine_proposal") {
        return Ok(None);
    }
    let snapshot: Option<String> =
        sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=?")
            .bind(request.run_id.to_string())
            .fetch_one(pool)
            .await?;
    let v1 = snapshot
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .is_some_and(|s| {
            s.pointer("/workflow/review_context_contract_version")
                .and_then(Value::as_str)
                == Some("v1")
        });
    if !v1 && payload.get("p113_review_context").is_none() {
        return Ok(None);
    }
    let mut conn = pool.acquire().await?;
    let mut read = conn.begin().await?;
    let built = build_expected(&mut read, request, payload).await;
    let (expected, projected) = match built {
        Ok(expected) => {
            let projected = project_delivery(request, &expected)
                .unwrap_or_else(|_| json!({"runtime_error":"delivered_context_unverifiable"}));
            (expected.projection, projected)
        }
        Err(_) => (
            json!({"runtime_error":"accepted_context_unavailable"}),
            json!({"runtime_error":"delivery_held"}),
        ),
    };
    read.commit().await?;
    drop(conn);
    let fingerprint = db::evidence_spool::sha256_hex(&serde_json::to_vec(&(
        request.agent_execution_id,
        request.stage_execution_id.as_deref(),
        payload.get("p113_review_context"),
        &expected,
        &projected,
        access_verified,
    ))?);
    let key = format!(
        "delivery:{}:{fingerprint}",
        request
            .agent_execution_id
            .map(|id| id.to_string())
            .unwrap_or_default()
    );
    let mut tx =
        db::writer::begin_repository_transaction(pool, "review_context_admission.observe").await?;
    let pass = payload
        .pointer("/p113_review_context/review_pass_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("unavailable");
    let result = admission::record_shadow_observation_tx(
        &mut tx,
        request.run_id,
        pass,
        &key,
        &expected,
        &projected,
        access_verified,
    )
    .await?;
    tx.commit().await?;
    ensure!(
        result.status == "pass" && result.decision == "release",
        "input_context_review_shadow_hold:{}",
        result.shadow_id
    );
    Ok(Some(result))
}

struct Expected {
    projection: Value,
    snapshot: Value,
    from_state: String,
    selected: String,
    target: String,
    input_names: BTreeSet<String>,
    historical_ids: BTreeSet<String>,
}

fn reference(run: RunId, value: &Value) -> Result<SourceReference> {
    if let Some(owner) = value.get("run_id") {
        ensure!(*owner == json!(run), "foreign source run");
    }
    let source = SourceReference {
        run_id: run,
        name: value["name"]
            .as_str()
            .context("source name missing")?
            .into(),
        producing_generation: value["producing_generation"]
            .as_i64()
            .or_else(|| value["generation"].as_i64())
            .context("source generation missing")?,
        source_sha256: value["source_sha256"]
            .as_str()
            .or_else(|| value["sha256"].as_str())
            .context("source hash missing")?
            .into(),
    };
    source.validate()?;
    Ok(source)
}

fn output_reference(record: &workflow_outputs::OutputVersion) -> SourceReference {
    SourceReference {
        run_id: record.run_id,
        name: record.name.clone(),
        producing_generation: record.generation,
        source_sha256: record.sha256.clone(),
    }
}

async fn required(
    conn: &mut SqliteConnection,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<workflow_outputs::OutputVersion> {
    workflow_outputs::read_at_conn(conn, run, name, generation)
        .await?
        .context("accepted writer input missing")
}

async fn build_expected(
    conn: &mut SqliteConnection,
    request: &acp::ExecutionRequest,
    payload: &Value,
) -> Result<Expected> {
    let handoff: WriterHandoff = serde_json::from_value(payload["p113_review_context"].clone())?;
    ensure!(
        handoff.run_id == request.run_id
            && Some(handoff.stage_execution_id.as_str()) == request.stage_execution_id.as_deref(),
        "handoff execution mismatch"
    );
    let row:(Option<String>,Option<String>,Option<String>,Option<String>)=sqlx::query_as(
        "SELECT workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash FROM runs WHERE id=?",
    ).bind(request.run_id.to_string()).fetch_one(&mut *conn).await?;
    let pair = workflow::snapshot_integrity::verify_complete_pair_v1(
        row.0.as_deref(),
        row.1.as_deref(),
        row.2.as_deref(),
        row.3.as_deref(),
    );
    let workflow::snapshot_integrity::SnapshotIntegrityV1::Verified(pair) = pair else {
        anyhow::bail!("frozen snapshot unavailable");
    };
    let snapshot: Value = serde_json::from_str(pair.workflow_json)?;
    ensure!(
        snapshot
            .pointer("/workflow/review_context_contract_version")
            .and_then(Value::as_str)
            == Some("v1"),
        "frozen review contract mismatch"
    );
    let summary = required(
        conn,
        request.run_id,
        "proposal_review_summary",
        handoff.accepted_review_generation,
    )
    .await?;
    ensure!(
        summary.generation == handoff.accepted_review_generation,
        "accepted review generation mismatch"
    );
    let summary_json: Value = serde_json::from_str(&summary.content)?;
    let corpus_gen = summary_json["review_corpus_ref"]["producing_generation"]
        .as_i64()
        .context("accepted corpus identity missing")?;
    let corpus = required(conn, request.run_id, CORPUS, corpus_gen).await?;
    ensure!(
        corpus.agent_execution_id.is_none() && corpus.generation == corpus_gen,
        "untrusted accepted corpus"
    );
    let manifest: Value = serde_json::from_str(&corpus.content)?;
    ensure!(
        manifest["run_id"] == json!(request.run_id)
            && manifest["review_pass_id"] == handoff.review_pass_id
            && manifest["stage_execution_id"] == corpus.stage_execution_id
            && manifest["attempt_number"] == corpus.attempt_number
            && manifest["review_context_contract_version"] == "v1"
            && summary_json["review_corpus_ref"]["source_sha256"] == corpus.sha256,
        "accepted corpus pass mismatch"
    );
    let scopes = review_context::current_scope_plans_conn(conn, request.run_id).await?;
    let scope = scopes
        .get(&handoff.review_pass_id)
        .context("accepted review scope missing")?;
    ensure!(
        review_context::proposal_is_current(conn, &scope.reviewed_proposal).await?
            && scope.reviewed_proposal
                == reference(request.run_id, &manifest["reviewed_proposal"])?,
        "accepted scope revision mismatch"
    );
    let (from,selected,target):(String,Option<String>,Option<String>)=sqlx::query_as(
        "SELECT current_state_id,selected_transition_id,selected_next_state_id FROM workflow_transition_cursors WHERE run_id=? AND cursor_status IN ('graph_transition_selected','operator_transition_selected')",
    ).bind(request.run_id.to_string()).fetch_optional(&mut *conn).await?.context("writer cursor missing")?;
    let selected = selected.context("selected transition missing")?;
    let target = target.context("selected target missing")?;
    ensure!(target == request.stage_id, "writer cursor target mismatch");
    let mut input_names: BTreeSet<String> = REQUIRED.iter().map(|name| (*name).into()).collect();
    if handoff.transition.is_some() {
        input_names.insert("proposal_decomposition_plan".into());
    }
    let mut sources = BTreeMap::new();
    let mut split = Value::Null;
    for name in &input_names {
        let record = required(
            conn,
            request.run_id,
            name,
            if name == CORPUS {
                corpus_gen
            } else {
                handoff.accepted_generation
            },
        )
        .await?;
        if name == "proposal_decomposition_plan" {
            split = serde_json::from_str(&record.content)?;
        }
        if name == "proposal_current" {
            ensure!(
                output_reference(&record) == scope.reviewed_proposal,
                "writer proposal mismatch"
            );
        }
        sources.insert(name.clone(), output_reference(&record));
    }
    for source in manifest["selected_review_versions"]
        .as_array()
        .context("selected sources missing")?
    {
        let source = reference(request.run_id, source)?;
        review_context::verify_source_tx(conn, &source).await?;
        ensure!(
            sources.insert(source.name.clone(), source).is_none(),
            "duplicate selected source"
        );
    }
    let expected_transition = transition(&snapshot, &from, &summary_json, &split)?;
    let backlog_json: Value = serde_json::from_str(
        &required(
            conn,
            request.run_id,
            "score_lift_backlog",
            handoff.accepted_review_generation,
        )
        .await?
        .content,
    )?;
    let mut obligations = Vec::new();
    let mut historical_ids = BTreeSet::new();
    for (index, item) in backlog_json["items"]
        .as_array()
        .context("accepted backlog items missing")?
        .iter()
        .enumerate()
    {
        let origin = item["source_review_pass_id"]
            .as_str()
            .unwrap_or(&handoff.review_pass_id);
        let retained = scopes.get(origin).context("accepted item origin missing")?;
        ensure!(
            retained.reviewed_proposal == scope.reviewed_proposal,
            "accepted origin proposal mismatch"
        );
        let revision = retained
            .items
            .iter()
            .find(|old| {
                item["id"] == old.item_id
                    && item["item_revision"].as_i64().unwrap_or(1) == old.item_revision
            })
            .context("accepted item revision missing")?;
        if revision.obligation.is_none() {
            historical_ids.insert(revision.item_id.clone());
        }
        obligations.push(obligation(
            revision,
            item,
            &sources["score_lift_backlog"],
            index,
        ));
    }
    let projection = projection(
        obligations,
        sources.into_values().collect(),
        &summary_json,
        expected_transition,
        &snapshot,
    );
    Ok(Expected {
        projection,
        snapshot,
        from_state: from,
        selected,
        target,
        input_names,
        historical_ids,
    })
}

fn obligation(
    revision: &ReviewItemRevision,
    raw: &Value,
    backlog: &SourceReference,
    index: usize,
) -> Value {
    let mut value = serde_json::to_value(revision).expect("serializable review item revision");
    if revision.obligation.is_none() {
        // A pre-metadata revision can report only what its pinned backlog
        // actually recorded. Its historical fields are never enrollment proof.
        let mut roles = BTreeSet::new();
        if let Some(required) = raw["required"].as_bool() {
            roles.insert(required);
        }
        for field in ["priority", "classification", "status"] {
            match raw[field].as_str() {
                Some("blocking" | "blocking_required_change" | "required_before_re_review") => {
                    roles.insert(true);
                }
                Some("advisory" | "advisory_follow_up") => {
                    roles.insert(false);
                }
                _ => {}
            }
        }
        value["required"] = if roles.len() == 1 {
            json!(roles.first())
        } else {
            Value::Null
        };
        for field in [
            "status",
            "status_basis",
            "owner",
            "owner_class",
            "resume_when",
        ] {
            if let Some(recorded) = raw.get(field) {
                value[field] = recorded.clone();
            }
        }
        value["historical_backlog_evidence"] = json!({"source":backlog,"selector":{"type":"json_pointer","pointer":format!("/items/{index}")}});
    }
    value
}

fn projection(
    obligations: Vec<Value>,
    sources: Vec<SourceReference>,
    summary: &Value,
    transition: String,
    snapshot: &Value,
) -> Value {
    let mut value = json!({"obligations":obligations,"sources":sources,"avg_score":summary["average_score"],
        "min_score":summary["min_individual_score"],"blocker_count":summary["blocker_count"],"transition":transition});
    if let Some(version) = snapshot.pointer("/workflow/review_obligation_schema_version") {
        value["review_obligation_schema_version"] = version.clone();
    }
    value
}

fn project_delivery(request: &acp::ExecutionRequest, expected: &Expected) -> Result<Value> {
    let records = request
        .input_manifest
        .as_ref()
        .and_then(|m| m.workflow_records())
        .context("actual workflow records missing")?;
    let mut inputs = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for record in records
        .iter()
        .filter(|r| !r.name.starts_with("retained_draft/"))
    {
        ensure!(
            inputs.insert(record.name.clone(), record).is_none(),
            "duplicate delivered input"
        );
        ensure!(
            db::evidence_spool::sha256_hex(record.content.as_bytes()) == record.sha256,
            "delivered bytes do not match digest"
        );
        sources.insert(
            record.name.clone(),
            SourceReference {
                run_id: request.run_id,
                name: record.name.clone(),
                producing_generation: record.generation,
                source_sha256: record.sha256.clone(),
            },
        );
    }
    ensure!(
        inputs.keys().cloned().collect::<BTreeSet<_>>() == expected.input_names,
        "delivered input set mismatch"
    );
    let summary: Value = serde_json::from_str(&inputs["proposal_review_summary"].content)?;
    let backlog: Value = serde_json::from_str(&inputs["score_lift_backlog"].content)?;
    let manifest: Value = serde_json::from_str(&inputs[CORPUS].content)?;
    for source in manifest["selected_review_versions"]
        .as_array()
        .context("delivered sources missing")?
    {
        let source = reference(request.run_id, source)?;
        ensure!(
            sources.insert(source.name.clone(), source).is_none(),
            "duplicate delivered selected source"
        );
    }
    let obligations = delivered_obligations(
        request.run_id,
        &backlog,
        &manifest,
        &sources["score_lift_backlog"],
        &expected.historical_ids,
    )?;
    let split = inputs
        .get("proposal_decomposition_plan")
        .map(|r| serde_json::from_str::<Value>(&r.content))
        .transpose()?
        .unwrap_or(Value::Null);
    let chosen = transition(&expected.snapshot, &expected.from_state, &summary, &split)?;
    let chosen = if chosen == expected.selected && expected.target == request.stage_id {
        chosen
    } else {
        format!("cursor_mismatch:{}:{chosen}", expected.selected)
    };
    Ok(projection(
        obligations,
        sources.into_values().collect(),
        &summary,
        chosen,
        &expected.snapshot,
    ))
}

fn delivered_obligations(
    run: RunId,
    backlog: &Value,
    manifest: &Value,
    source: &SourceReference,
    historical_ids: &BTreeSet<String>,
) -> Result<Vec<Value>> {
    let pass = backlog["review_pass_id"]
        .as_str()
        .context("delivered backlog pass missing")?;
    let inventory = manifest["source_issues"]
        .as_array()
        .context("delivered source inventory missing")?;
    let mut result = Vec::new();
    for (index, item) in backlog["items"]
        .as_array()
        .context("delivered backlog items missing")?
        .iter()
        .enumerate()
    {
        let criteria = if item["criteria"].is_array() {
            serde_json::from_value::<Vec<ReviewCriterion>>(item["criteria"].clone())?
        } else {
            let mut criteria = Vec::new();
            for id in item["source_issue_ids"]
                .as_array()
                .context("delivered source links missing")?
            {
                let issue = id
                    .as_str()
                    .or_else(|| id["issue_id"].as_str())
                    .context("delivered issue ID missing")?;
                let available = inventory
                    .iter()
                    .filter(|v| v["issue_id"] == issue)
                    .filter(|v| {
                        id.get("source").is_none_or(|s| {
                            reference(run, s).ok() == reference(run, &v["source"]).ok()
                        })
                    })
                    .collect::<Vec<_>>();
                ensure!(available.len() == 1, "ambiguous delivered issue source");
                let source = reference(run, &available[0]["source"])?;
                criteria.push(ReviewCriterion {
                    criterion_id: issue.into(),
                    required: true,
                    sources: vec![EvidenceReference {
                        source: source.clone(),
                        selector: serde_json::from_value(available[0]["selector"].clone())
                            .context("delivered issue selector missing")?,
                    }],
                    source_issue_ids: vec![SourceIssueReference {
                        source,
                        issue_id: issue.into(),
                    }],
                });
            }
            crate::review_context_settlement::qualify_colliding_criteria(&mut criteria)?;
            criteria
        };
        let id = item["id"].as_str().context("delivered item ID missing")?;
        result.push(obligation(
            &ReviewItemRevision {
                run_id: run,
                source_review_pass_id: item["source_review_pass_id"]
                    .as_str()
                    .unwrap_or(pass)
                    .into(),
                item_id: id.into(),
                item_revision: item["item_revision"].as_i64().unwrap_or(1),
                previous_item_revision: item["previous_item_revision"].as_i64(),
                obligation: if historical_ids.contains(id) {
                    None
                } else {
                    Some(ReviewObligation::from_backlog_item(item)?)
                },
                criteria,
            },
            item,
            source,
            index,
        ));
    }
    Ok(result)
}

fn transition(snapshot: &Value, from: &str, summary: &Value, split: &Value) -> Result<String> {
    let mut matched = Vec::new();
    for (index, t) in snapshot["states"][from]["transitions"]
        .as_array()
        .context("frozen transition graph missing")?
        .iter()
        .enumerate()
    {
        if condition(
            t["when"]
                .as_str()
                .context("frozen transition expression missing")?,
            snapshot,
            summary,
            split,
        )? {
            matched.push(format!(
                "{from}__to__{}__{index}",
                t["to"]
                    .as_str()
                    .context("frozen transition target missing")?
            ));
        }
    }
    ensure!(
        matched.len() == 1,
        "frozen review transition is ambiguous or missing"
    );
    Ok(matched.remove(0))
}

fn condition(expression: &str, snapshot: &Value, summary: &Value, split: &Value) -> Result<bool> {
    if let Some((a, b)) = expression.split_once(" or ") {
        return Ok(
            condition(a, snapshot, summary, split)? | condition(b, snapshot, summary, split)?
        );
    }
    if let Some((a, b)) = expression.split_once(" and ") {
        return Ok(
            condition(a, snapshot, summary, split)? & condition(b, snapshot, summary, split)?
        );
    }
    let resolve = |token: &str| -> Result<Value> {
        let token = token.trim();
        let value = if let Some(name) = token.strip_prefix("vars.") {
            snapshot["variables"][name].clone()
        } else if let Some(name) = token.strip_prefix("proposal_review_summary.") {
            summary[name].clone()
        } else if let Some(name) = token.strip_prefix("proposal_decomposition_plan.") {
            split[name].clone()
        } else if token.starts_with('\'') && token.ends_with('\'') {
            json!(&token[1..token.len() - 1])
        } else {
            serde_json::from_str(token)?
        };
        ensure!(!value.is_null(), "frozen transition operand missing");
        Ok(value)
    };
    for op in [" <= ", " >= ", " != ", " == ", " < ", " > "] {
        if let Some((a, b)) = expression.split_once(op) {
            let (a, b) = (resolve(a)?, resolve(b)?);
            return Ok(match op {
                " == " => a == b || a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| a == b),
                " != " => !(a == b || a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| a == b)),
                _ => {
                    let (a, b) = a
                        .as_f64()
                        .zip(b.as_f64())
                        .context("non-numeric frozen transition comparison")?;
                    match op {
                        " <= " => a <= b,
                        " >= " => a >= b,
                        " < " => a < b,
                        " > " => a > b,
                        _ => unreachable!(),
                    }
                }
            });
        }
    }
    resolve(expression)?
        .as_bool()
        .context("unsupported frozen review transition")
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::repos::{review_context_admission as admission, workflow_conflicts};
    use domain::{
        ids::{AgentExecutionId, IdeaId, StageExecutionId},
        workflow_conflict::WorkflowTransitionCursorRecord,
    };

    async fn publish(
        pool: &SqlitePool,
        run: RunId,
        stage: StageExecutionId,
        key: &str,
        values: BTreeMap<String, String>,
    ) -> Result<i64> {
        let head = workflow_outputs::current_generation(pool, run).await?;
        workflow_outputs::commit(
            pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage.to_string(),
                agent_execution_id: None,
                expected_generation: head,
                idempotency_key: key,
                inputs: &[],
                outputs: &values,
            },
        )
        .await
    }

    async fn fixture() -> Result<(SqlitePool, acp::ExecutionRequest, Value, String)> {
        fixture_in(db::pool::create_pool("sqlite::memory:").await?, false).await
    }

    async fn fixture_in(
        pool: SqlitePool,
        historical: bool,
    ) -> Result<(SqlitePool, acp::ExecutionRequest, Value, String)> {
        let run = RunId::new();
        let idea = IdeaId::new();
        let stage = StageExecutionId::new();
        let writer = StageExecutionId::new();
        let agent = AgentExecutionId::new();
        let mut snapshot=json!({"workflow":{"review_context_contract_version":"v1","execution":{"artifact_transport":"versioned_api"}},
            "variables":{"proposal_score_target":9.0,"min_individual_proposal_score":8.0},
            "states":{"review":{"transitions":[
                {"to":"refine","when":"proposal_review_summary.average_score < vars.proposal_score_target or proposal_review_summary.min_individual_score < vars.min_individual_proposal_score or proposal_review_summary.blocker_count > 0"},
                {"to":"decompose","when":"proposal_review_summary.average_score >= vars.proposal_score_target and proposal_review_summary.min_individual_score >= vars.min_individual_proposal_score and proposal_review_summary.blocker_count == 0"}
            ]}}});
        if !historical {
            snapshot["workflow"]["review_obligation_schema_version"] = json!(domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION);
        }
        let snapshot = snapshot.to_string();
        let catalog = "{}";
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'test','test','2026-12-09T00:00:00Z')")
            .bind(idea.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash) VALUES (?,?,'running','wf','wf','unused','unused','2026-12-09T00:00:00Z','refine',?,?,?,?)")
            .bind(run.to_string()).bind(idea.to_string()).bind(&snapshot).bind(catalog)
            .bind(db::evidence_spool::sha256_hex(snapshot.as_bytes())).bind(db::evidence_spool::sha256_hex(catalog.as_bytes())).execute(&pool).await?;
        for (id, name) in [(stage, "review"), (writer, "refine")] {
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,?,?,'running','2026-12-09T00:00:00Z')")
                .bind(id.to_string()).bind(run.to_string()).bind(name).bind(name).execute(&pool).await?;
        }
        let gen = publish(
            &pool,
            run,
            stage,
            "source",
            BTreeMap::from([
                ("proposal_current".into(), "proposal".into()),
                ("idea_brief".into(), "goal".into()),
                (
                    "review-source".into(),
                    json!({"issues":[{"issue_id":"one"},{"issue_id":"two"},{"issue_id":"three"}]})
                        .to_string(),
                ),
            ]),
        )
        .await?;
        let original = required(&mut *pool.acquire().await?, run, "review-source", gen).await?;
        let proposal = required(&mut *pool.acquire().await?, run, "proposal_current", gen).await?;
        let src = crate::review_context_handoff::InputRef::from(&original);
        let manifest = json!({"run_id":run,"review_context_contract_version":"v1","review_pass_id":stage,
            "stage_execution_id":stage,"attempt_number":1,"reviewed_proposal":crate::review_context_handoff::InputRef::from(&proposal),
            "selected_review_versions":[src],"source_issues":crate::review_context_handoff::source_issues(&src,&serde_json::from_str(&original.content)?)?});
        let corpus_gen = publish(
            &pool,
            run,
            stage,
            "corpus",
            BTreeMap::from([(CORPUS.into(), manifest.to_string())]),
        )
        .await?;
        let corpus = required(&mut *pool.acquire().await?, run, CORPUS, corpus_gen).await?;
        let corpus_ref = crate::review_context_handoff::corpus_ref(&corpus, &manifest);
        let summary = json!({"review_pass_id":stage,"review_corpus_ref":corpus_ref,"average_score":8.5,"min_individual_score":8.0,"blocker_count":0});
        let mut backlog = json!({"review_pass_id":stage,"review_corpus_ref":corpus_ref,"items":[{"id":"merged","required":false,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","source_issue_ids":["one","two","three"]}]});
        if historical {
            backlog["items"][0] = json!({"id":"merged","source_issue_ids":["one","two","three"]});
        }
        let outputs = BTreeMap::from([
            ("proposal_review_summary".into(), summary.to_string()),
            ("score_lift_backlog".into(), backlog.to_string()),
            ("proposal_fact_digest".into(), "digest".into()),
            ("run_state".into(), "run context".into()),
        ]);
        let accepted = publish(&pool, run, stage, "accepted-pass", outputs.clone()).await?;
        let mut tx = pool.begin().await?;
        if historical {
            let criteria = manifest["source_issues"]
                .as_array()
                .unwrap()
                .iter()
                .map(|issue| {
                    let source = output_reference(&original);
                    Ok(ReviewCriterion {
                        criterion_id: issue["issue_id"].as_str().unwrap().into(),
                        required: true,
                        sources: vec![EvidenceReference {
                            source: source.clone(),
                            selector: serde_json::from_value(issue["selector"].clone())?,
                        }],
                        source_issue_ids: vec![SourceIssueReference {
                            source,
                            issue_id: issue["issue_id"].as_str().unwrap().into(),
                        }],
                    })
                })
                .collect::<Result<_>>()?;
            review_context::accept_scope_plan_tx(
                &mut tx,
                &ReviewerScopePlan {
                    run_id: run,
                    source_review_pass_id: stage.to_string(),
                    review_pass_id: format!("accepted:{stage}"),
                    reviewed_proposal: output_reference(&proposal),
                    assignments: vec![],
                    items: vec![ReviewItemRevision {
                        run_id: run,
                        source_review_pass_id: stage.to_string(),
                        item_id: "merged".into(),
                        item_revision: 1,
                        previous_item_revision: None,
                        obligation: None,
                        criteria,
                    }],
                },
            )
            .await?;
        } else {
            crate::review_context_settlement::register_accepted_backlog_tx(
                &mut tx, run, accepted, &outputs,
            )
            .await?;
        }
        tx.commit().await?;
        workflow_conflicts::upsert_transition_cursor(
            &pool,
            &WorkflowTransitionCursorRecord {
                schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
                run_id: run.to_string(),
                current_state_id: "review".into(),
                cursor_status: "graph_transition_selected".into(),
                resume_policy: "continue_from_selected_transition".into(),
                selected_transition_id: Some("review__to__refine__0".into()),
                selected_next_state_id: Some("refine".into()),
                conflict_id: None,
                conflict_fingerprint: None,
                candidate_transition_hash: Some("trusted".into()),
                terminal_failure_reason: None,
                updated_at: chrono::Utc::now(),
            },
        )
        .await?;
        let mut inputs = Vec::new();
        let mut refs = Vec::new();
        for name in REQUIRED {
            let record = required(&mut *pool.acquire().await?, run, name, accepted).await?;
            refs.push(crate::review_context_handoff::InputRef::from(&record));
            inputs.push(acp::input_context::WorkflowInput {
                name: record.name,
                generation: record.generation,
                sha256: record.sha256,
                content: record.content,
            });
        }
        let handoff = WriterHandoff {
            schema_version: "review_context_handoff_v1".into(),
            run_id: run,
            stage_execution_id: writer.to_string(),
            review_pass_id: stage.to_string(),
            accepted_generation: accepted,
            accepted_review_generation: accepted,
            inputs: refs,
            reconstructed_sources: Vec::new(),
            transition: None,
        };
        let payload = json!({"task_name":"refine_proposal","p113_review_context":handoff});
        let mut request: acp::ExecutionRequest = serde_json::from_value(
            json!({"run_id":run,"stage_id":"refine","stage_execution_id":writer,
            "agent_id":"proposal_writer","agent_execution_id":agent,"provider":"fixture","model":null,"effort":null,"workspace_root":"unused","prompt":"refine"}),
        )?;
        request.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
            run, inputs,
        ));
        Ok((pool, request, payload, snapshot))
    }

    async fn enable_after_observation(
        pool: &SqlitePool,
        request: &acp::ExecutionRequest,
        shadow: &admission::ShadowResult,
    ) -> Result<()> {
        let proof = admission::AdmissionReleaseProof {
            schema_version: "p113_review_context_admission_v1".into(),
            build_identity: admission::executing_build_identity()?.into(),
            contract_version: admission::CONTRACT_VERSION,
            cutover_policy_revision: admission::CUTOVER_POLICY_REVISION.into(),
            gate: "review-context".into(),
            gate_passed: true,
            shadow_id: shadow.shadow_id.clone(),
            shadow_sha256: shadow.shadow_sha256.clone(),
            admission_revision: shadow.admission_revision,
            status: "pass".into(),
            decision: "release".into(),
        };
        let generation = publish(
            pool,
            request.run_id,
            request.stage_execution_id.as_deref().unwrap().parse()?,
            "release-proof",
            BTreeMap::from([(
                "review_context_admission_proof".into(),
                serde_json::to_string(&proof)?,
            )]),
        )
        .await?;
        let source = required(
            &mut *pool.acquire().await?,
            request.run_id,
            "review_context_admission_proof",
            generation,
        )
        .await?;
        assert!(
            admission::enable_admission(
                pool,
                shadow.admission_revision,
                &output_reference(&source)
            )
            .await?
            .enabled
        );
        Ok(())
    }

    #[test]
    fn review_context_historical_obligation_role_requires_unambiguous_backlog_fields() {
        let run = RunId::new();
        let original = SourceReference {
            run_id: run,
            name: "score_lift_backlog".into(),
            producing_generation: 7,
            source_sha256: "a".repeat(64),
        };
        let revision = ReviewItemRevision {
            run_id: run,
            source_review_pass_id: "pass".into(),
            item_id: "item".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria: vec![],
        };
        for (raw, expected) in [
            (
                json!({"priority":"advisory","owner_class":"release_planner"}),
                json!(false),
            ),
            (
                json!({"classification":"blocking_required_change"}),
                json!(true),
            ),
            (json!({"priority":"advisory","required":true}), Value::Null),
        ] {
            let item = obligation(&revision, &raw, &original, 3);
            assert_eq!(item["required"], expected);
            assert_eq!(item["owner_class"], raw["owner_class"]);
            assert!(item["status"].is_null());
            assert_eq!(
                item["historical_backlog_evidence"]["source"],
                json!(original)
            );
            assert_eq!(
                item["historical_backlog_evidence"]["selector"]["pointer"],
                "/items/3"
            );
        }
    }

    #[tokio::test]
    async fn review_context_pre_metadata_v1_writer_resumes_exact_accepted_pass() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let url = format!("sqlite://{}?mode=rwc", dir.path().join("old.db").display());
        async fn reopen(url: &str) -> Result<SqlitePool> {
            let pool = db::pool::create_pool(url).await?;
            db::writer::register_shared_writer(
                &pool,
                std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
            )
            .await?;
            Ok(pool)
        }
        let (pool, mut request, payload, _) = fixture_in(reopen(&url).await?, true).await?;
        let handoff: WriterHandoff =
            serde_json::from_value(payload["p113_review_context"].clone())?;
        let persisted = serde_json::to_string(&handoff)?;
        pool.close().await;
        let pool = reopen(&url).await?;
        let resumed: WriterHandoff = serde_json::from_str(&persisted)?;
        let records =
            crate::review_context_handoff::verified_inputs(&pool, request.run_id, &resumed).await?;
        assert_eq!(records.len(), 7);
        let backlog = records
            .iter()
            .find(|r| r.name == "score_lift_backlog")
            .unwrap();
        let body: Value = serde_json::from_str(&backlog.content)?;
        assert!(body["items"][0].get("required").is_none());
        let expected_hash = backlog.sha256.clone();
        let view = review_context::readback(&pool, request.run_id).await?;
        assert!(view.passes[0].scope_plan.items[0].obligation.is_none());
        for (index, manifest) in [
            acp::input_context::InputManifest::from_workflow_records(
                request.run_id,
                records.clone(),
            ),
            acp::input_context::InputManifest::from_workflow_records_for_file_outputs(
                request.run_id,
                records,
                &[],
                &[],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            request.input_manifest = Some(manifest);
            let result = observe_delivery(&pool, &request, &payload, true)
                .await?
                .unwrap();
            let item = &result.actual_projection["obligations"][0];
            assert_eq!(item["required"], Value::Null);
            assert!(item["owner_class"].is_null() && item["status"].is_null());
            assert_eq!(
                item["historical_backlog_evidence"]["source"]["source_sha256"],
                expected_hash
            );
            if index == 0 {
                continue;
            }
            let error = enable_after_observation(&pool, &request, &result)
                .await
                .unwrap_err();
            assert!(error
                .downcast_ref::<admission::AdmissionError>()
                .is_some_and(|e| matches!(e, admission::AdmissionError::InvalidProof)));
            let lane = admission::RuntimeLaneProof {
                tested_build: None,
                schema_version: "review_context_gate_runtime_v1".into(),
                transport: "files".into(),
                status: "pass".into(),
                decision: "release".into(),
                run_id: result.run_id,
                review_pass_id: result.review_pass_id.clone(),
                shadow_id: result.shadow_id.clone(),
                shadow_sha256: result.shadow_sha256.clone(),
                admission_revision: result.admission_revision,
                ordinary_input_count: 7,
                split_input_count: 8,
                initial_normalizer: true,
                source_restored: false,
                scope_count: 1,
                source_refs: serde_json::from_value(result.expected_projection["sources"].clone())?,
                shadow_result: result.clone(),
                shadow_results: vec![result],
            };
            lane.validate()?;
            assert!(
                !lane.supports_current_obligations(),
                "an old role cannot qualify native cutover evidence"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn review_context_internal_scope_consumers_do_not_read_historical_tables() -> Result<()> {
        let (pool, request, payload, _) = fixture().await?;
        let mut tx = pool.begin().await?;
        // Simulate unavailable historical storage on this connection only.
        // Any statement reading history fails regardless of SQL column projection.
        sqlx::query("CREATE TEMP VIEW review_item_decisions AS SELECT * FROM unavailable_history")
            .execute(&mut *tx)
            .await?;
        sqlx::query("CREATE TEMP VIEW review_item_events AS SELECT * FROM unavailable_history")
            .execute(&mut *tx)
            .await?;
        let handoff: WriterHandoff =
            serde_json::from_value(payload["p113_review_context"].clone())?;
        let backlog = required(
            &mut tx,
            request.run_id,
            "score_lift_backlog",
            handoff.accepted_generation,
        )
        .await?;
        let outputs = BTreeMap::from([("score_lift_backlog".into(), backlog.content)]);
        crate::review_context_settlement::register_accepted_backlog_tx(
            &mut tx,
            request.run_id,
            handoff.accepted_generation,
            &outputs,
        )
        .await?;
        let assignment = crate::review_context_handoff::reviewer_assignment_conn(
            &mut tx,
            request.run_id,
            "next",
            &["reviewer".into()],
            handoff.accepted_generation,
        )
        .await?;
        assert_eq!(assignment.items.len(), 1);
        assert_eq!(
            build_expected(&mut tx, &request, &payload)
                .await?
                .projection["obligations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        tx.rollback().await?;
        Ok(())
    }

    #[tokio::test]
    async fn review_context_runtime_shadow_pass_and_failure_are_real_observations() -> Result<()> {
        let (pool, request, payload, snapshot) = fixture().await?;
        let good = observe_delivery(&pool, &request, &payload, true)
            .await?
            .context("observation missing")?;
        assert_eq!((&*good.status, &*good.decision), ("pass", "release"));
        assert_eq!(
            json!(good.review_pass_id),
            payload["p113_review_context"]["review_pass_id"]
        );
        assert_eq!(
            good.expected_projection["obligations"][0]["criteria"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            good.actual_projection["transition"],
            "review__to__refine__0"
        );
        assert_eq!(
            observe_delivery(&pool, &request, &payload, true).await?,
            Some(good.clone())
        );
        enable_after_observation(&pool, &request, &good).await?;
        let mut broken = request.clone();
        let mut records = broken
            .input_manifest
            .as_ref()
            .unwrap()
            .workflow_records()
            .unwrap()
            .to_vec();
        let backlog = records
            .iter_mut()
            .find(|r| r.name == "score_lift_backlog")
            .unwrap();
        let mut value: Value = serde_json::from_str(&backlog.content)?;
        value["items"][0]["source_issue_ids"] = json!(["one", "two"]);
        backlog.content = value.to_string();
        backlog.sha256 = db::evidence_spool::sha256_hex(backlog.content.as_bytes());
        broken.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
            request.run_id,
            records,
        ));
        assert!(observe_delivery(&pool, &broken, &payload, true)
            .await
            .unwrap_err()
            .to_string()
            .contains("shadow_hold"));
        let state = admission::readback(&pool).await?;
        assert!(!state.enabled);
        let bad = admission::read_shadow(&pool, state.latest_shadow_id.as_deref().unwrap())
            .await?
            .unwrap();
        assert_eq!((&*bad.status, &*bad.decision), ("fail", "hold"));
        assert!(bad.mismatch_dimensions.contains(&"obligations".into()));
        assert_eq!(
            bad.expected_projection["avg_score"],
            bad.actual_projection["avg_score"]
        );
        let persisted: String =
            sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=?")
                .bind(request.run_id.to_string())
                .fetch_one(&pool)
                .await?;
        assert_eq!(persisted, snapshot);
        Ok(())
    }

    #[tokio::test]
    async fn review_context_runtime_shadow_denial_and_missing_scope_hold_existing_frozen_run(
    ) -> Result<()> {
        let (pool, request, payload, snapshot) = fixture().await?;
        let good = observe_delivery(&pool, &request, &payload, true)
            .await?
            .unwrap();
        enable_after_observation(&pool, &request, &good).await?;
        assert!(observe_delivery(&pool, &request, &payload, false)
            .await
            .is_err());
        let state = admission::readback(&pool).await?;
        let denied = admission::read_shadow(&pool, state.latest_shadow_id.as_deref().unwrap())
            .await?
            .unwrap();
        assert_eq!(denied.mismatch_dimensions, vec!["source_access"]);
        sqlx::query("DELETE FROM review_context_heads WHERE run_id=?")
            .bind(request.run_id.to_string())
            .execute(&pool)
            .await?;
        assert!(observe_delivery(&pool, &request, &payload, true)
            .await
            .is_err());
        let state = admission::readback(&pool).await?;
        let missing = admission::read_shadow(&pool, state.latest_shadow_id.as_deref().unwrap())
            .await?
            .unwrap();
        assert!(missing
            .mismatch_dimensions
            .contains(&"invalid_expected_projection".into()));
        let persisted: String =
            sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=?")
                .bind(request.run_id.to_string())
                .fetch_one(&pool)
                .await?;
        assert_eq!(persisted, snapshot);
        Ok(())
    }
}
