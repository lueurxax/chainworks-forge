//! Accepted review decisions are derived from frozen selection, never issuer prose.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use db::repos::{review_context, workflow_outputs};
use domain::ids::RunId;
use domain::review_context::{
    CriterionAssignment, DecisionIssuer, EvidenceReference, EvidenceSelector, ReviewCriterion,
    ReviewItemDecisionV1, ReviewItemRevision, ReviewerScopePlan, SourceIssueReference,
    SourceReference,
};
use serde_json::Value;
use sqlx::PgConnection;

fn source_reference(run_id: RunId, value: &Value) -> Result<SourceReference> {
    ensure!(
        value
            .get("run_id")
            .is_none_or(|id| id == &serde_json::json!(run_id)),
        "source belongs to another run"
    );
    Ok(SourceReference {
        run_id,
        name: value["name"]
            .as_str()
            .context("missing review source name")?
            .into(),
        producing_generation: value["producing_generation"]
            .as_i64()
            .or_else(|| value["generation"].as_i64())
            .context("missing review source generation")?,
        source_sha256: value["source_sha256"]
            .as_str()
            .or_else(|| value["sha256"].as_str())
            .context("missing review source digest")?
            .into(),
    })
}

pub(crate) async fn backlog_items(
    conn: &mut PgConnection,
    run_id: RunId,
    frontier: i64,
    backlog_json: &Value,
) -> Result<Vec<ReviewItemRevision>> {
    // Only the explicitly frozen pre-metadata v1 contract accepts its original
    // backlog shape. Verify its stored digest before using the historical exception.
    let row: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT workflow_snapshot_json,workflow_snapshot_hash FROM runs WHERE id=$1")
            .bind(run_id.to_string())
            .fetch_one(&mut *conn)
            .await?;
    let historical = if let Some(raw) = row.0 {
        let snapshot: Value = serde_json::from_str(&raw)?;
        let metadata = &snapshot["workflow"];
        if let Some(version) = metadata.get("review_obligation_schema_version") {
            ensure!(
                version.as_u64()
                    == Some(u64::from(
                        domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION
                    )),
                "unsupported review obligation schema version"
            );
            false
        } else if metadata["review_context_contract_version"] == "v1" {
            ensure!(
                row.1.as_deref() == Some(db::evidence_spool::sha256_hex(raw.as_bytes()).as_str()),
                "historical review workflow snapshot integrity mismatch"
            );
            true
        } else {
            false
        }
    } else {
        false
    };
    let source_pass = backlog_json["review_pass_id"]
        .as_str()
        .context("backlog has no review pass")?;
    let mut origins = BTreeMap::new();
    let mut selectors = BTreeMap::new();
    let mut selector_uses = std::collections::HashMap::new();
    let generation = backlog_json["review_corpus_ref"]["producing_generation"]
        .as_i64()
        .context("backlog has no pinned corpus generation")?;
    {
        let original =
            workflow_outputs::read_at_conn(conn, run_id, "review_corpus_bundle_v2", generation)
                .await?
                .context("source review manifest unavailable")?;
        ensure!(
            original.generation == generation
                && generation <= frontier
                && original.agent_execution_id.is_none()
                && backlog_json["review_corpus_ref"]["source_sha256"].as_str()
                    == Some(original.sha256.as_str()),
            "source review manifest generation or digest mismatch"
        );
        let original_json: Value = serde_json::from_str(&original.content)?;
        if let Some(issues) = original_json["source_issues"].as_array() {
            for issue in issues {
                let issue_id = issue["issue_id"]
                    .as_str()
                    .context("source issue has no ID")?;
                let source = source_reference(run_id, &issue["source"])?;
                let selector: EvidenceSelector = if let Some(selector) = issue.get("selector") {
                    serde_json::from_value(selector.clone())?
                } else {
                    // Older system inventories can be upgraded from their exact
                    // source bytes, without falling back to the whole document.
                    let record = review_context::verify_source_tx(conn, &source).await?;
                    let value: Value = serde_json::from_str(&record.content)?;
                    let issues = crate::review_context_handoff::source_issues(
                        &crate::review_context_handoff::InputRef::from(&record),
                        &value,
                    )?;
                    let matched = issues
                        .iter()
                        .filter(|v| v["issue_id"] == issue_id)
                        .collect::<Vec<_>>();
                    ensure!(
                        matched.len() == 1,
                        "source issue fragment unavailable or ambiguous"
                    );
                    serde_json::from_value(matched[0]["selector"].clone())
                        .context("source issue fragment selector missing")?
                };
                let key = (
                    issue_id.to_owned(),
                    source.name.clone(),
                    source.producing_generation,
                    source.source_sha256.clone(),
                );
                let source_selectors = selector_uses
                    .entry(source.clone())
                    .or_insert_with(std::collections::HashMap::new);
                *source_selectors.entry(selector.clone()).or_insert(0usize) += 1;
                ensure!(
                    selectors.insert(key, selector).is_none(),
                    "duplicate source issue fragment"
                );
                origins
                    .entry(issue_id.to_owned())
                    .or_insert_with(Vec::new)
                    .push(source);
            }
        }
    }
    let mut items = Vec::new();
    let mut criterion_sources = std::collections::HashMap::new();
    for item in backlog_json["items"]
        .as_array()
        .context("backlog items unavailable")?
    {
        let item_id = item["id"]
            .as_str()
            .context("backlog item has no ID")?
            .to_owned();
        let item_revision = item["item_revision"].as_i64().unwrap_or(1);
        let criteria = if let Some(explicit) = item.get("criteria").filter(|value| !value.is_null())
        {
            serde_json::from_value::<Vec<ReviewCriterion>>(explicit.clone())?
        } else {
            let mut criteria = Vec::new();
            for entry in item["source_issue_ids"]
                .as_array()
                .context("missing backlog source links")?
            {
                let id = entry
                    .as_str()
                    .or_else(|| entry["issue_id"].as_str())
                    .context("missing source issue identity")?;
                let available = origins.get(id).context("unknown selected source issue")?;
                let source = if let Some(source) = entry.get("source") {
                    let source = source_reference(run_id, source)?;
                    ensure!(
                        available.contains(&source),
                        "source issue is outside pinned manifest"
                    );
                    source
                } else {
                    ensure!(
                        available.len() == 1,
                        "ambiguous source issue requires qualified identity"
                    );
                    available[0].clone()
                };
                let selector = selectors
                    .get(&(
                        id.to_owned(),
                        source.name.clone(),
                        source.producing_generation,
                        source.source_sha256.clone(),
                    ))
                    .context("selected source issue fragment missing")?
                    .clone();
                criteria.push(ReviewCriterion {
                    criterion_id: id.into(),
                    required: true,
                    sources: vec![EvidenceReference {
                        source: source.clone(),
                        selector,
                    }],
                    source_issue_ids: vec![SourceIssueReference {
                        source,
                        issue_id: id.into(),
                    }],
                });
            }
            qualify_colliding_criteria(&mut criteria)?;
            criteria
        };
        validate_criterion_coverage(item, &criteria, &origins)?;
        if item["criteria"].is_array() {
            for criterion in &criteria {
                let mut covered = vec![false; criterion.source_issue_ids.len()];
                for evidence in &criterion.sources {
                    ensure!(
                        evidence.source.run_id == run_id,
                        "criterion evidence belongs to another run"
                    );
                    ensure!(
                        criterion
                            .source_issue_ids
                            .iter()
                            .any(|issue| issue.source == evidence.source),
                        "criterion evidence is outside its declared sources"
                    );
                    if !criterion_sources.contains_key(&evidence.source) {
                        let source =
                            review_context::verify_source_tx(conn, &evidence.source).await?;
                        criterion_sources.insert(evidence.source.clone(), source.content);
                    }
                    let mut linked = false;
                    for (n, issue) in criterion
                        .source_issue_ids
                        .iter()
                        .enumerate()
                        .filter(|(_, issue)| issue.source == evidence.source)
                    {
                        let parent = selectors
                            .get(&(
                                issue.issue_id.clone(),
                                issue.source.name.clone(),
                                issue.source.producing_generation,
                                issue.source.source_sha256.clone(),
                            ))
                            .context("missing pinned criterion source selector")?;
                        // Multiple issue IDs in one original string share a single
                        // pinned selector. Its subranges have no per-ID provenance.
                        let shared = selector_uses[&issue.source][parent] > 1;
                        if domain::review_evidence::contains_fragment(
                            criterion_sources[&evidence.source].as_bytes(),
                            parent,
                            &evidence.selector,
                            shared,
                        )? {
                            covered[n] = true;
                            linked = true;
                        }
                    }
                    ensure!(
                        linked,
                        "criterion evidence lies outside its declared source issues"
                    );
                }
                ensure!(
                    covered.into_iter().all(|v| v),
                    "criterion evidence omits a declared source issue"
                );
            }
        }
        items.push(ReviewItemRevision {
            run_id,
            source_review_pass_id: item["source_review_pass_id"]
                .as_str()
                .unwrap_or(source_pass)
                .into(),
            item_id,
            item_revision,
            previous_item_revision: item["previous_item_revision"].as_i64(),
            obligation: if historical {
                None
            } else {
                Some(domain::review_context::ReviewObligation::from_backlog_item(
                    item,
                )?)
            },
            criteria,
        });
    }
    Ok(items)
}

/// The ordinary local ID remains stable when it is unique within this item.
/// Distinct selected sources sharing a local ID each need an independent result.
pub(crate) fn qualify_colliding_criteria(criteria: &mut [ReviewCriterion]) -> Result<()> {
    let mut counts = BTreeMap::new();
    for criterion in criteria.iter() {
        *counts
            .entry(criterion.criterion_id.clone())
            .or_insert(0usize) += 1;
    }
    for criterion in criteria.iter_mut() {
        if counts[&criterion.criterion_id] > 1 {
            let issue = &criterion.source_issue_ids[0];
            let mut qualified = serde_json::to_string(&(
                &issue.issue_id,
                &issue.source.name,
                issue.source.producing_generation,
                &issue.source.source_sha256,
            ))?;
            while counts.contains_key(&qualified) {
                qualified.insert(0, '@');
            }
            criterion.criterion_id = qualified;
        }
    }
    criteria.sort_by(|a, b| a.criterion_id.cmp(&b.criterion_id));
    Ok(())
}

fn validate_criterion_coverage(
    item: &Value,
    criteria: &[ReviewCriterion],
    origins: &BTreeMap<String, Vec<SourceReference>>,
) -> Result<()> {
    let mut expected = BTreeSet::new();
    let fallback = vec![Value::String(
        item["id"].as_str().context("missing item ID")?.into(),
    )];
    let declared = item["source_issue_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .unwrap_or(&fallback);
    for value in declared {
        let id = value
            .as_str()
            .or_else(|| value["issue_id"].as_str())
            .context("missing qualified issue ID")?;
        let available = origins.get(id).context("unknown selected issue")?;
        let selected = if let Some(source) = value.get("source") {
            let run = available.first().context("missing origin")?.run_id;
            let exact = source_reference(run, source)?;
            ensure!(
                available.contains(&exact),
                "qualified issue source mismatch"
            );
            vec![exact]
        } else {
            ensure!(
                available.len() == 1,
                "ambiguous source issue requires qualified identity"
            );
            available.clone()
        };
        for source in selected {
            expected.insert((
                id.to_owned(),
                source.name,
                source.producing_generation,
                source.source_sha256,
            ));
        }
    }
    let mut covered = BTreeSet::new();
    for criterion in criteria {
        ensure!(
            !criterion.sources.is_empty() && !criterion.source_issue_ids.is_empty(),
            "criterion has no selected source evidence"
        );
        for issue in &criterion.source_issue_ids {
            let key = (
                issue.issue_id.clone(),
                issue.source.name.clone(),
                issue.source.producing_generation,
                issue.source.source_sha256.clone(),
            );
            ensure!(
                expected.contains(&key),
                "criterion source does not belong to item"
            );
            ensure!(
                criterion
                    .sources
                    .iter()
                    .any(|evidence| evidence.source == issue.source),
                "criterion source evidence is unlinked"
            );
            if criterion.required {
                covered.insert(key);
            }
        }
    }
    ensure!(
        covered == expected,
        "required criteria omit selected source issues"
    );
    Ok(())
}

/// The accepted backlog is visible before a writer or subsequent reviewer starts.
/// Pin immutable evidence belonging to omitted siblings that the aggregate will
/// retain under an older origin. Current items are pinned by the normal strict
/// prevalidation. Do not fetch unrelated historical plans or infer permissions
/// from editable text: these are typed, already accepted criterion references.
pub(crate) async fn pin_retained_backlog_sources(
    pool: &sqlx::PgPool,
    run: RunId,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    let Some(body) = outputs.get("score_lift_backlog") else {
        return Ok(());
    };
    let backlog: Value = serde_json::from_str(body)?;
    let pass = backlog["review_pass_id"]
        .as_str()
        .context("backlog has no pass")?;
    let mut replaced = BTreeMap::<String, BTreeSet<String>>::new();
    for item in backlog["items"]
        .as_array()
        .context("backlog items unavailable")?
    {
        if let Some(origin) = item["source_review_pass_id"]
            .as_str()
            .filter(|origin| *origin != pass)
        {
            replaced.entry(origin.into()).or_default().insert(
                item["id"]
                    .as_str()
                    .context("backlog item has no ID")?
                    .into(),
            );
        }
    }
    if replaced.is_empty() {
        return Ok(());
    }
    let mut conn = pool.acquire().await?;
    let retained = review_context::current_scope_plans_conn(&mut conn, run).await?;
    let mut sources = BTreeMap::<(String, i64), SourceReference>::new();
    for (origin, ids) in replaced {
        let plan = retained
            .get(&origin)
            .context("explicit item origin is not an accepted pass")?;
        for item in plan
            .items
            .iter()
            .filter(|item| !ids.contains(&item.item_id))
        {
            for criterion in &item.criteria {
                for source in criterion
                    .sources
                    .iter()
                    .map(|e| &e.source)
                    .chain(criterion.source_issue_ids.iter().map(|issue| &issue.source))
                {
                    ensure!(
                        source.run_id == run,
                        "retained evidence belongs to another run"
                    );
                    let key = (source.name.clone(), source.producing_generation);
                    if let Some(old) = sources.insert(key, source.clone()) {
                        ensure!(old == *source, "conflicting retained source identity");
                    }
                }
            }
        }
    }
    for source in sources.values() {
        review_context::verify_source_tx(&mut conn, source).await?;
    }
    Ok(())
}

pub(crate) async fn register_accepted_backlog_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    generation: i64,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    let Some(body) = outputs.get("score_lift_backlog") else {
        return Ok(());
    };
    let value: Value = serde_json::from_str(body)?;
    let backlog = workflow_outputs::read_at_conn(conn, run_id, "score_lift_backlog", generation)
        .await?
        .context("accepted backlog not found")?;
    let proposal =
        workflow_outputs::read_at_metadata_conn(conn, run_id, "proposal_current", generation)
            .await?
            .context("accepted backlog has no proposal")?;
    let source_pass = value["review_pass_id"]
        .as_str()
        .context("backlog has no pass")?;
    let items = backlog_items(conn, run_id, backlog.generation, &value).await?;
    let retained = review_context::current_scope_plans_conn(conn, run_id).await?;
    let mut groups = BTreeMap::<String, BTreeMap<String, ReviewItemRevision>>::new();
    // Keep an envelope for the current accepted pass, even when every item
    // explicitly continues an older origin or this pass has an empty backlog.
    groups.insert(source_pass.into(), BTreeMap::new());
    let mut current_ids = BTreeSet::new();
    for item in items {
        ensure!(
            current_ids.insert(item.item_id.clone()),
            "duplicate backlog response identity"
        );
        let origin = item.source_review_pass_id.clone();
        if origin != source_pass && !groups.contains_key(&origin) {
            let previous = retained
                .get(&origin)
                .context("explicit item origin is not an accepted pass")?;
            ensure!(
                previous.items.iter().any(|old| old.item_id == item.item_id),
                "explicit item origin does not contain predecessor"
            );
            groups.insert(
                origin.clone(),
                previous
                    .items
                    .iter()
                    .cloned()
                    .map(|old| (old.item_id.clone(), old))
                    .collect(),
            );
        }
        if origin != source_pass {
            ensure!(
                groups[&origin].contains_key(&item.item_id),
                "explicit item origin does not contain predecessor"
            );
        }
        groups
            .entry(origin)
            .or_default()
            .insert(item.item_id.clone(), item);
    }
    let reviewed_proposal = SourceReference {
        run_id,
        name: proposal.name,
        producing_generation: proposal.generation,
        source_sha256: proposal.sha256,
    };
    for (origin, items) in groups {
        review_context::accept_scope_plan_tx(
            conn,
            &ReviewerScopePlan {
                run_id,
                source_review_pass_id: origin,
                review_pass_id: format!("accepted:{source_pass}"),
                reviewed_proposal: reviewed_proposal.clone(),
                items: items.into_values().collect(),
                assignments: Vec::new(),
            },
        )
        .await?;
    }
    Ok(())
}

/// The all-selected-reviewers assignment is declared before dispatch. Here its
/// logical owners are bound to their completed, selected execution identities.
pub(crate) async fn accept_review_scope_and_decisions_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    review_pass_id: &str,
    corpus: &Value,
    frontier: i64,
) -> Result<()> {
    let selected = corpus["selected_review_versions"]
        .as_array()
        .context("missing selected review versions")?;
    let owners: Vec<DecisionIssuer> = selected
        .iter()
        .map(|record| {
            Ok(DecisionIssuer::Reviewer {
                agent_execution_id: record["agent_execution_id"]
                    .as_str()
                    .context("selected review has no execution")?
                    .into(),
            })
        })
        .collect::<Result<_>>()?;
    ensure!(
        !owners.is_empty(),
        "review assignment has no selected owners"
    );
    let mut frozen = None;
    for record in selected {
        let execution = record["agent_execution_id"]
            .as_str()
            .context("selected review has no execution")?;
        let (work_id,payload,role):(String,String,String)=sqlx::query_as("SELECT w.id,w.payload_json,a.agent_id FROM work_items w JOIN agent_executions a ON a.id=forge.field(w.payload_json,'$.p058_claimed.agent_execution_id') WHERE w.run_id=$1 AND a.id=$2 AND a.stage_execution_id=$3 AND w.status='completed' AND w.kind='invoke_agent'")
            .bind(run_id.to_string()).bind(execution).bind(review_pass_id).fetch_one(&mut *conn).await?;
        let payload: Value = serde_json::from_str(&payload)?;
        let assignment = review_context::reviewer_assignments::resolve_assignment_conn(conn,run_id,&work_id,&payload).await?;
        crate::review_context_handoff::assignment_sources(&assignment,run_id,review_pass_id,&role)?;
        if let Some(first) = &frozen {
            ensure!(
                first == &assignment,
                "P113: selected reviewers used different assignment snapshots"
            );
        } else {
            frozen = Some(assignment);
        }
    }
    let frozen = frozen.context("P113: missing frozen reviewer assignment")?;
    let selected_ids: Vec<String> =
        serde_json::from_value(corpus["selected_reviewer_ids"].clone())?;
    ensure!(
        frozen.selected_agent_ids == selected_ids,
        "P113: frozen reviewer cohort changed without reassignment"
    );
    let expected = crate::review_context_handoff::reviewer_assignment_conn(
        conn,
        run_id,
        review_pass_id,
        &selected_ids,
        frontier,
    )
    .await?;
    ensure!(
        frozen == expected,
        "P113: retained review assignment changed after dispatch"
    );
    crate::review_context_handoff::ensure_assignment_sources_tx(conn, &frozen).await?;
    // Publish every retained origin before accepting any decision, including
    // verified items absent from the newest backlog and same IDs in other origins.
    for origin in &frozen.source_review_pass_ids {
        let items: Vec<_> = frozen
            .items
            .iter()
            .filter(|item| &item.source_review_pass_id == origin)
            .map(|item| ReviewItemRevision {
                run_id,
                source_review_pass_id: origin.clone(),
                item_id: item.item_id.clone(),
                item_revision: item.item_revision,
                previous_item_revision: item.previous_item_revision,
                obligation: item.obligation.clone(),
                criteria: item.criteria.clone(),
            })
            .collect();
        let assignments = items
            .iter()
            .flat_map(|item| {
                item.criteria.iter().map(|criterion| CriterionAssignment {
                    item_id: item.item_id.clone(),
                    item_revision: item.item_revision,
                    criterion_id: criterion.criterion_id.clone(),
                    owners: owners.clone(),
                })
            })
            .collect();
        review_context::accept_scope_plan_tx(
            conn,
            &ReviewerScopePlan {
                run_id,
                source_review_pass_id: origin.clone(),
                review_pass_id: review_pass_id.into(),
                reviewed_proposal: frozen.reviewed_proposal.clone(),
                items,
                assignments,
            },
        )
        .await?;
    }
    for record in selected {
        let publication = source_reference(run_id, record)?;
        let output = workflow_outputs::read_at_conn(
            conn,
            run_id,
            &publication.name,
            publication.producing_generation,
        )
        .await?
        .context("selected decision source unavailable")?;
        ensure!(
            output.generation == publication.producing_generation
                && output.sha256 == publication.source_sha256,
            "selected decision source integrity mismatch"
        );
        let output_json: Value = serde_json::from_str(&output.content)?;
        if let Some(decisions) = output_json.get("review_item_decisions") {
            for decision in serde_json::from_value::<Vec<ReviewItemDecisionV1>>(decisions.clone())?
            {
                ensure!(decision.run_id==run_id && decision.review_pass_id==review_pass_id && frozen.source_review_pass_ids.contains(&decision.source_review_pass_id),"P113: decision does not belong to the current origin-qualified review assignment");
                review_context::accept_decision_tx(conn, &decision, &publication).await?;
            }
        }
    }
    Ok(())
}

/// Author responses are indexed from the same atomic publication as the draft.
pub(crate) async fn record_author_coverage_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    let Some(coverage) = outputs.get("proposal_feedback_coverage") else {
        return Ok(());
    };
    let coverage: Value = serde_json::from_str(coverage)?;
    let source_pass = coverage["source_review_pass_id"]
        .as_str()
        .context("coverage has no source pass")?;
    let mut answers = BTreeSet::new();
    for category in [
        "backlog_items_addressed",
        "backlog_items_unresolved",
        "backlog_items_deferred",
        "backlog_items_disputed",
    ] {
        for item in coverage[category]
            .as_array()
            .context("coverage category missing")?
        {
            let id = item
                .as_str()
                .or_else(|| item["id"].as_str())
                .context("coverage item has no ID")?;
            ensure!(answers.insert(id.to_owned()), "duplicate author response");
        }
    }
    let generation: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(run_id.to_string())
    .fetch_one(&mut *conn)
    .await?;
    let mut by_origin = BTreeMap::<String, Vec<String>>::new();
    if let Some(backlog) =
        workflow_outputs::read_at_conn(conn, run_id, "score_lift_backlog", generation).await?
    {
        let backlog: Value = serde_json::from_str(&backlog.content)?;
        ensure!(
            backlog["review_pass_id"] == source_pass,
            "coverage does not address the accepted backlog pass"
        );
        for id in answers {
            let matching: Vec<_> = backlog["items"]
                .as_array()
                .context("coverage backlog unavailable")?
                .iter()
                .filter(|item| item["id"] == id)
                .collect();
            ensure!(
                matching.len() == 1,
                "coverage item is absent or ambiguous in accepted backlog"
            );
            let origin = matching[0]["source_review_pass_id"]
                .as_str()
                .unwrap_or(source_pass);
            by_origin.entry(origin.into()).or_default().push(id);
        }
    } else {
        by_origin.insert(source_pass.into(), answers.into_iter().collect());
    }
    for (origin, ids) in by_origin {
        review_context::record_author_answers_tx(conn, run_id, &origin, &ids).await?;
    }
    Ok(())
}

fn delivered_worktree(request: &acp::ExecutionRequest) -> Option<&str> {
    request.worktree_root.as_deref().filter(|root| {
        !root.is_empty()
            && (request.execution_root().ok() == Some(*root)
                || request.prompt.contains(*root)
                || request
                    .expected_output_paths
                    .iter()
                    .any(|path| std::path::Path::new(path).starts_with(root))
                || request
                    .expected_outputs
                    .iter()
                    .any(|spec| std::path::Path::new(&spec.target_path).starts_with(root)))
    })
}

/// Preserve legacy handoff semantics while applying explicitly configured
/// source rights at the same dispatch boundary as the v1 transport.
pub(crate) async fn admit_dispatch_context(
    pool: &sqlx::PgPool,
    request: &acp::ExecutionRequest,
    payload: &Value,
    versioned_review: bool,
) -> Result<()> {
    if versioned_review {
        return admit_provider_context(pool, request, payload).await;
    }
    use db::repos::review_source_access::{self, Recipient};
    let started = std::time::Instant::now();
    let access = match (&request.stage_execution_id, request.agent_execution_id) {
        (Some(stage), Some(execution)) => {
            let recipient = Recipient::Agent {
                run_id: request.run_id,
                stage_execution_id: stage.clone(),
                role_id: request.agent_id.clone(),
                agent_execution_id: execution.to_string(),
            };
            review_source_access::admit_provider_request(
                pool,
                &recipient,
                &[],
                delivered_worktree(request),
            )
            .await
            .map(|_| ())
        }
        _ => {
            review_source_access::admit_unscoped_legacy_workspace(pool, Some(request.run_id)).await
        }
    };
    if let Err(error) = access {
        record_release_observation(
            pool,
            request,
            started.elapsed().as_secs_f64() * 1000.0,
            Some("required_source_access_denied"),
        )
        .await?;
        return Err(error).context("input_context_review_source_access_denied");
    }
    Ok(())
}

/// Expand every copied manifest's provenance before releasing bytes to ACP.
/// The assembling operator's identity is never used for the recipient check.
pub(crate) async fn admit_provider_context(
    pool: &sqlx::PgPool,
    request: &acp::ExecutionRequest,
    payload: &Value,
) -> Result<()> {
    use db::repos::review_source_access::{self, Recipient};
    let authorization_started = std::time::Instant::now();
    let execution = request
        .agent_execution_id
        .context("input_context_review_execution_missing")?;
    let stage = request
        .stage_execution_id
        .as_deref()
        .context("input_context_review_stage_missing")?;
    let recipient = Recipient::Agent {
        run_id: request.run_id,
        stage_execution_id: stage.into(),
        role_id: request.agent_id.clone(),
        agent_execution_id: execution.to_string(),
    };
    let sources = dispatch_sources(pool, request, payload, authorization_started).await?;
    let access = review_source_access::admit_provider_request(
        pool,
        &recipient,
        &sources,
        delivered_worktree(request),
    )
    .await;
    let authorization_ms = authorization_started.elapsed().as_secs_f64() * 1000.0;
    if let Err(error) = access {
        // The rejected delivery must close enrollment durably as well. Preserve
        // the uniform authorization error even when parity cannot be built.
        let _ = crate::review_context_shadow::observe_delivery(pool, request, payload, false).await;
        record_release_observation(
            pool,
            request,
            authorization_ms,
            Some("required_source_access_denied"),
        )
        .await?;
        return Err(error).context("input_context_review_source_access_denied");
    }
    let shadow = crate::review_context_shadow::observe_delivery(pool, request, payload, true).await;
    record_release_observation(
        pool,
        request,
        authorization_ms,
        shadow
            .as_ref()
            .err()
            .map(|_| "review_transition_parity_mismatch"),
    )
    .await?;
    shadow?;
    Ok(())
}

pub(crate) async fn dispatch_sources(
    pool: &sqlx::PgPool,
    request: &acp::ExecutionRequest,
    payload: &Value,
    authorization_started: std::time::Instant,
) -> Result<Vec<SourceReference>> {
    let stage = request.stage_execution_id.as_deref().context("input_context_review_stage_missing")?;
    let mut sources = BTreeMap::new();
    if let Some(records) = request
        .input_manifest
        .as_ref()
        .and_then(|manifest| manifest.workflow_records())
    {
        for record in records {
            if !record.name.starts_with("retained_draft/") {
                let source = SourceReference {
                    run_id: request.run_id,
                    name: record.name.clone(),
                    producing_generation: record.generation,
                    source_sha256: record.sha256.clone(),
                };
                sources.insert((source.name.clone(), source.producing_generation), source);
            }
        }
    }
    add_handoff_sources(
        request.run_id,
        stage,
        &payload["p113_review_context"],
        &mut sources,
    )?;
    if payload["task_name"]
        .as_str()
        .is_some_and(|task| task.starts_with("dynamic_review_"))
    {
        if let Err(error) =
            add_reviewer_assignment_sources(pool, request, payload, &mut sources).await
        {
            db::repos::review_context_admission::disable_admission(
                pool,
                "selection_manifest_mismatch",
            )
            .await?;
            record_release_observation(
                pool,
                request,
                authorization_started.elapsed().as_secs_f64() * 1000.0,
                Some("selection_manifest_mismatch"),
            )
            .await?;
            return Err(error);
        }
    }
    Ok(sources.into_values().collect())
}

/// Only this engine-owned typed assignment contributes retained evidence refs.
/// Editable proposal/reviewer objects and prompt text never declare authority.
async fn add_reviewer_assignment_sources(
    pool: &sqlx::PgPool,
    request: &acp::ExecutionRequest,
    payload: &Value,
    sources: &mut BTreeMap<(String, i64), SourceReference>,
) -> Result<()> {
    use sqlx::Connection;
    let stage = request
        .stage_execution_id
        .as_deref()
        .context("P113: reviewer stage missing")?;
    let execution = request
        .agent_execution_id
        .context("missing reviewer execution")?;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let candidates: Vec<(String, String)> = sqlx::query_as(
        "SELECT w.id,w.payload_json FROM work_items w JOIN agent_executions e
         ON e.id=forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')
         JOIN stage_executions s ON s.id=e.stage_execution_id AND s.run_id=w.run_id
         WHERE w.run_id=$1 AND w.kind='invoke_agent' AND e.id=$2 AND e.stage_execution_id=$3 AND e.agent_id=$4
         AND forge.field(w.payload_json,'$.stage_execution_id')=e.stage_execution_id LIMIT 2")
        .bind(request.run_id.to_string()).bind(execution.to_string()).bind(stage).bind(&request.agent_id)
        .fetch_all(&mut *tx).await?;
    let [(work_id, stored)] = candidates.as_slice() else {
        anyhow::bail!("reviewer work unavailable");
    };
    let stored: Value = serde_json::from_str(stored)?;
    let (assignment, legacy_origin) = review_context::reviewer_assignments::resolve_for_dispatch_conn(
        &mut tx,
        request.run_id,
        work_id,
        &stored,
    )
    .await?;
    use review_context::reviewer_assignments::{INLINE, REFERENCE};
    let matches = match (payload.get(REFERENCE), payload.get(INLINE)) {
        (Some(reference), None) => Some(reference) == stored.get(REFERENCE),
        (None, Some(old)) => *old == serde_json::to_value(&assignment)?,
        _ => false,
    };
    ensure!(
        matches
            && payload["p060_input_generation"] == stored["p060_input_generation"]
            && payload["targeted_retry"] == stored["targeted_retry"],
        "reviewer invocation differs from queued assignment"
    );
    let exact = crate::review_context_handoff::assignment_sources(
        &assignment,
        request.run_id,
        &assignment.review_pass_id,
        &request.agent_id,
    )?;
    tx.commit().await?;
    drop(conn);
    ensure!(
        request.prompt.contains(&format!(
            "P113 independent review assignment: {}\n",
            serde_json::to_string(&assignment)?
        )),
        "P113: reviewer prompt lost its frozen assignment"
    );
    crate::review_context_handoff::ensure_assignment_sources(pool, &assignment).await?;
    if let Some(origin) = legacy_origin {
        review_context::reviewer_assignments::normalize_repaired_origin(pool, &origin).await?;
    }
    for source in exact {
        let key = (source.name.clone(), source.producing_generation);
        if let Some(previous) = sources.insert(key, source.clone()) {
            ensure!(
                previous == source,
                "P113: conflicting retained source identity"
            );
        }
    }
    Ok(())
}

pub(crate) async fn record_release_observation(
    pool: &sqlx::PgPool,
    request: &acp::ExecutionRequest,
    elapsed_ms: f64,
    hold: Option<&str>,
) -> Result<()> {
    let Some(stage) = request.stage_execution_id.as_deref() else {
        return Ok(());
    };
    crate::review_context_handoff::observe_package_phase(
        pool,
        request.run_id,
        stage,
        "authorization",
        elapsed_ms.ceil() as u64,
        hold,
    )
    .await
}

// Editable proposal/reviewer text is data, never an authorization manifest.
// Real copied-source dependencies are expanded from immutable engine generation
// metadata in review_source_access, not inferred from arbitrary JSON keys.
fn add_handoff_sources(
    run: RunId,
    stage: &str,
    value: &Value,
    sources: &mut BTreeMap<(String, i64), SourceReference>,
) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let handoff: crate::review_context_handoff::WriterHandoff =
        serde_json::from_value(value.clone())?;
    ensure!(
        handoff.run_id == run && handoff.stage_execution_id == stage,
        "input_context_foreign_review_source"
    );
    ensure!(
        handoff.schema_version == "review_context_handoff_v1",
        "input_context_unknown_review_handoff"
    );
    for input in handoff
        .inputs
        .into_iter()
        .chain(handoff.reconstructed_sources)
        .chain(handoff.transition.map(|t| t.input))
    {
        let source = SourceReference {
            run_id: run,
            name: input.name,
            producing_generation: input.producing_generation,
            source_sha256: input.source_sha256,
        };
        source.validate()?;
        let key = (source.name.clone(), source.producing_generation);
        if let Some(previous) = sources.get(&key) {
            ensure!(
                previous == &source,
                "input_context_conflicting_review_source"
            );
        }
        sources.insert(key, source);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::repos::review_source_access::{self, PolicyRule, Recipient};
    use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
    use serde_json::json;

    #[tokio::test]
    async fn review_storage_full_large_aggregate_settlement_has_no_filesystem_reads() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("aggregate.db");
        let pool = crate::pg_fixture::open(&format!("{}", path.display())).await?;
        db::writer::register_shared_writer(
            &pool,
            std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
        )
        .await?;
        let (run, idea, stage) = (
            RunId::new(),
            IdeaId::new(),
            StageExecutionId::new().to_string(),
        );
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(idea.to_string())
            .execute(&pool)
            .await?;
        let snapshot=json!({"workflow":{"review_context_contract_version":"v1","review_obligation_schema_version":domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION}}).to_string();
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json) VALUES($1,$2,'running','test','test','unused','unused','now',$3)").bind(run.to_string()).bind(idea.to_string()).bind(snapshot).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let seed=BTreeMap::from([
            ("proposal_current".into(),"large accepted proposal ".repeat(1024)),
            ("native_review_source".into(),json!({"issues":[{"issue_id":"one","text":"exact source fragment"}],"context":"x".repeat(70_000)}).to_string()),
        ]);
        workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "seed",
                inputs: &[],
                outputs: &seed,
            },
        )
        .await?;
        let source = workflow_outputs::read_at(&pool, run, "native_review_source", 1)
            .await?
            .unwrap();
        let issues = crate::review_context_handoff::source_issues(
            &crate::review_context_handoff::InputRef::from(&source),
            &serde_json::from_str(&source.content)?,
        )?;
        let corpus = BTreeMap::from([(
            "review_corpus_bundle_v2".into(),
            json!({"source_issues":issues,"context":"c".repeat(12_000)}).to_string(),
        )]);
        workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 1,
                idempotency_key: "corpus",
                inputs: &[],
                outputs: &corpus,
            },
        )
        .await?;
        let manifest = workflow_outputs::read_at(&pool, run, "review_corpus_bundle_v2", 2)
            .await?
            .unwrap();
        let aggregate=BTreeMap::from([
            ("proposal_review_summary".into(),json!({"summary":"large full aggregate","context":"s".repeat(4096)}).to_string()),
            ("score_lift_backlog".into(),json!({"review_pass_id":"normal-pass","review_corpus_ref":{"producing_generation":2,"source_sha256":manifest.sha256},"items":[{"id":"one","source_issue_ids":["one"],"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"exact selected finding"}],"context":"b".repeat(5000)}).to_string()),
        ]);
        let request = workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 2,
            idempotency_key: "aggregate",
            inputs: &[],
            outputs: &aggregate,
        };
        let prepared = workflow_outputs::prepare(&pool, &request).await?;
        // Every large object, including newly prepared backlog/summary and the
        // non-review source used by selectors, is unavailable to filesystem I/O.
        let hashes: Vec<String> = sqlx::query_scalar(
            "SELECT sha256 FROM workflow_output_objects WHERE inline_body IS NULL",
        )
        .fetch_all(&pool)
        .await?;
        let mut files = std::collections::BTreeSet::from_iter(hashes);
        files.extend(
            aggregate
                .values()
                .map(|body| db::evidence_spool::sha256_hex(body.as_bytes())),
        );
        assert!(
            files.len() >= 5,
            "must exercise external proposal/corpus/backlog/evidence"
        );
        let root = db::session_store::connection::objects(&pool)?;
        // Proposal and selector bodies live here. Review bodies are owned
        // by PostgreSQL and have no corresponding file, even during prepare.
        for value in seed.values() {
            assert!(root.join(db::evidence_spool::sha256_hex(value.as_bytes())).is_file());
        }
        let offline = dir.path().join("offline");
        std::fs::rename(&root, &offline)?;
        assert!(!root.exists());
        let op = db::writer::class_a_operation(
            "workflow_outputs.commit",
            db::write_class::WriteLane::CriticalBarrier,
            "full-aggregate",
        );
        let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
        let accepted = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
        crate::workflow_records::index_accepted(&mut tx, &request, accepted, &[]).await?;
        tx.commit().await?;
        let readback = review_context::readback(&pool, run).await?;
        assert_eq!(readback.passes.len(), 1);
        assert_eq!(
            readback.passes[0].scope_plan.items[0].criteria[0].sources[0]
                .source
                .source_sha256,
            source.sha256
        );
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_backlog_settlement_never_reopens_external_proposal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("settlement.db");
        let pool =
            crate::pg_fixture::open(&format!("{}", db_path.display())).await?;
        db::writer::register_shared_writer(
            &pool,
            std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
        )
        .await?;
        let (run, idea, stage) = (
            RunId::new(),
            IdeaId::new(),
            StageExecutionId::new().to_string(),
        );
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(idea.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let corpus = json!({"source_issues":[]}).to_string();
        let proposal = "verified before writer acquisition ".repeat(256);
        let outputs = BTreeMap::from([
            ("proposal_current".into(), proposal.clone()),
            ("review_corpus_bundle_v2".into(), corpus.clone()),
            ("score_lift_backlog".into(), json!({"review_pass_id":"empty-pass","review_corpus_ref":{"producing_generation":1,"source_sha256":db::evidence_spool::sha256_hex(corpus.as_bytes())},"items":[]}).to_string()),
        ]);
        let generation = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "aggregate",
                inputs: &[],
                outputs: &outputs,
            },
        )
        .await?;
        let verified = workflow_outputs::read_at(&pool, run, "proposal_current", generation)
            .await?
            .unwrap();
        assert_eq!(verified.content, proposal);
        let inline: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT inline_body FROM workflow_output_objects WHERE sha256=$1")
                .bind(&verified.sha256)
                .fetch_one(&pool)
                .await?;
        assert!(
            inline.is_none(),
            "regression must exercise an external >2048-byte proposal"
        );
        // Make any attempted filesystem read fail deterministically after the
        // pre-writer validation. SQLite metadata remains fully available.
        let path = std::path::PathBuf::from(format!("{}.workflow-objects", db_path.display()))
            .join(&verified.sha256);
        std::fs::rename(&path, dir.path().join("verified-proposal"))?;
        let op = db::writer::class_a_operation(
            "workflow_outputs.commit",
            db::write_class::WriteLane::CriticalBarrier,
            "aggregate-index",
        );
        let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
        register_accepted_backlog_tx(&mut tx, run, generation, &outputs).await?;
        tx.commit().await?;
        let view = review_context::readback(&pool, run).await?;
        assert_eq!(view.passes.len(), 1);
        assert_eq!(
            view.passes[0].scope_plan.reviewed_proposal.source_sha256,
            verified.sha256
        );
        Ok(())
    }

    #[tokio::test]
    async fn review_context_release_checks_copied_source_after_revocation() -> Result<()> {
        revocation_case("current").await
    }
    #[tokio::test]
    async fn review_context_legacy_policy_holds_without_enabling_v1() -> Result<()> {
        revocation_case("legacy").await
    }
    #[tokio::test]
    async fn review_context_independent_same_role_stage_retains_its_rights() -> Result<()> {
        revocation_case("independent").await
    }

    #[tokio::test]
    async fn review_context_new_retry_attempt_preserves_denial_and_durable_hold() -> Result<()> {
        revocation_case("new_attempt").await
    }
    async fn revocation_case(case: &str) -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let run = RunId::new();
        let idea = IdeaId::new();
        let stage = StageExecutionId::new();
        let agent = AgentExecutionId::new();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'review','review','2026-12-09T00:00:00Z')",
        )
        .bind(idea.to_string())
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','2026-12-09T00:00:00Z')")
            .bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'refine','refine','running','2026-12-09T00:00:00Z')")
            .bind(stage.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'proposal_writer','fixture','running','2026-12-09T00:00:00Z')")
            .bind(agent.to_string()).bind(stage.to_string()).execute(&pool).await?;
        let stage_key = stage.to_string();
        let original = BTreeMap::from([("restricted_review".into(), "restricted evidence".into())]);
        let source_generation = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage_key,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "restricted",
                inputs: &[],
                outputs: &original,
            },
        )
        .await?;
        let restricted = SourceReference {
            run_id: run,
            name: "restricted_review".into(),
            producing_generation: source_generation,
            source_sha256: db::evidence_spool::sha256_hex(b"restricted evidence"),
        };
        let copied = json!({"selected_review_versions":[restricted]});
        let body = serde_json::to_string(&copied)?;
        let benign_proposal = json!({"example":{"name":"cache-entry","generation":1,"sha256":"a".repeat(64),"run_id":RunId::new()}}).to_string();
        let copied_outputs = BTreeMap::from([
            ("score_lift_backlog".into(), body.clone()),
            ("proposal_current".into(), benign_proposal.clone()),
        ]);
        let copy_generation = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage_key,
                agent_execution_id: None,
                expected_generation: source_generation,
                idempotency_key: "copied",
                inputs: &["restricted_review".into()],
                outputs: &copied_outputs,
            },
        )
        .await?;
        let mut request: acp::ExecutionRequest = serde_json::from_value(json!({
            "run_id":run,"stage_id":"refine","stage_execution_id":stage,
            "agent_id":"proposal_writer","agent_execution_id":agent,"provider":"fixture",
            "model":null,"effort":null,"workspace_root":"unused","prompt":"refine"
        }))?;
        request.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
            run,
            vec![
                acp::input_context::WorkflowInput {
                    name: "score_lift_backlog".into(),
                    generation: copy_generation,
                    sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
                    content: body,
                },
                acp::input_context::WorkflowInput {
                    name: "proposal_current".into(),
                    generation: copy_generation,
                    sha256: db::evidence_spool::sha256_hex(benign_proposal.as_bytes()),
                    content: benign_proposal,
                },
            ],
        ));
        let recipient = Recipient::Agent {
            run_id: run,
            stage_execution_id: stage.to_string(),
            role_id: "proposal_writer".into(),
            agent_execution_id: agent.to_string(),
        };
        // A mediated cache authorization grants these immutable bytes, not
        // unconfined OS access. Retroactive OS revocation has its own explicit
        // hold tests; this case verifies revocation accepted before dispatch.
        let cached_source = SourceReference {
            run_id: run,
            name: "score_lift_backlog".into(),
            producing_generation: copy_generation,
            source_sha256: db::evidence_spool::sha256_hex(
                copied_outputs["score_lift_backlog"].as_bytes(),
            ),
        };
        let cached =
            review_source_access::admit_release(&pool, &recipient, &[cached_source.clone()], None)
                .await?;
        review_source_access::configure(
            &pool,
            run,
            0,
            &[PolicyRule {
                recipient: recipient.clone(),
                source_name: "restricted_review".into(),
                allowed: false,
            }],
        )
        .await?;
        assert!(
            review_source_access::admit_release(&pool, &recipient, &[cached_source], Some(&cached))
                .await
                .is_err(),
            "accepted revocation invalidates copied-source cache authorization before dispatch"
        );
        if case == "legacy" {
            let mut unrelated = request.clone();
            unrelated.input_manifest = None;
            assert!(
                admit_dispatch_context(&pool, &unrelated, &Value::Null, false)
                    .await
                    .is_err(),
                "legacy dispatch must obey configured source policy without a v1 upgrade"
            );
            review_source_access::configure(&pool, run, 1, &[]).await?;
            admit_dispatch_context(&pool, &unrelated, &Value::Null, false).await?;
            let scopes: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM review_scope_plans WHERE run_id=$1")
                    .bind(run.to_string())
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(
                scopes, 0,
                "policy-only legacy guard must not create v1 scope or shadow data"
            );
            return Ok(());
        }
        if case == "independent" {
            let other_stage = StageExecutionId::new();
            let other_agent = AgentExecutionId::new();
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'independent','independent','running','2026-12-10T00:00:00Z')")
                .bind(other_stage.to_string()).bind(run.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'proposal_writer','fixture','running','2026-12-10T00:00:00Z')")
                .bind(other_agent.to_string()).bind(other_stage.to_string()).execute(&pool).await?;
            let mut independent = request.clone();
            independent.agent_execution_id = Some(other_agent);
            independent.stage_execution_id = Some(other_stage.to_string());
            admit_provider_context(&pool, &independent, &Value::Null).await?;
            return Ok(());
        }
        if case == "new_attempt" {
            let retry_stage = StageExecutionId::new();
            let retry_agent = AgentExecutionId::new();
            let (iteration, attempt): (i64, i64) =
                sqlx::query_as("SELECT iteration,attempt_number FROM stage_executions WHERE id=$1")
                    .bind(stage.to_string())
                    .fetch_one(&pool)
                    .await?;
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at) VALUES($1,$2,'refine','refine','running',$3,$4,'2026-12-10T00:00:00Z')")
                .bind(retry_stage.to_string()).bind(run.to_string()).bind(iteration).bind(attempt+1).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'proposal_writer','fixture','running','2026-12-10T00:00:00Z')")
                .bind(retry_agent.to_string()).bind(retry_stage.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO retry_stage_execution_authorities(id,run_id,stage_id,target_stage_execution_id,entry_kind,authority_state,created_at,updated_at) VALUES($1,$2,'refine',$3,'full_stage_retry','active','now','now')")
                .bind(format!("retry-{retry_stage}")).bind(run.to_string()).bind(retry_stage.to_string()).execute(&pool).await?;
            let mut retried = request.clone();
            retried.agent_execution_id = Some(retry_agent);
            retried.stage_execution_id = Some(retry_stage.to_string());
            retried.input_manifest = None;
            assert!(admit_dispatch_context(&pool, &retried, &Value::Null, false)
                .await
                .is_err());
            let status: String =
                sqlx::query_scalar("SELECT status FROM stage_executions WHERE id=$1")
                    .bind(retry_stage.to_string())
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(
                status, "blocked",
                "source denial must leave a durable hold before dispatch"
            );
            review_source_access::configure(&pool, run, 1, &[]).await?;
            admit_dispatch_context(&pool, &retried, &Value::Null, false).await?;
            return Ok(());
        }
        let allowed_agent = AgentExecutionId::new();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'allowed_reader','fixture','running','2026-12-09T00:00:00Z')")
            .bind(allowed_agent.to_string()).bind(stage.to_string()).execute(&pool).await?;
        let mut allowed = request.clone();
        allowed.agent_id = "allowed_reader".into();
        allowed.agent_execution_id = Some(allowed_agent);
        admit_provider_context(&pool, &allowed, &Value::Null).await?;
        sqlx::query("UPDATE agent_executions SET status='failed' WHERE id=$1")
            .bind(agent.to_string())
            .execute(&pool)
            .await?;
        let retry_agent = AgentExecutionId::new();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'proposal_writer','fixture','running','2026-12-09T00:00:00Z')")
            .bind(retry_agent.to_string()).bind(stage.to_string()).execute(&pool).await?;
        let mut retry = request.clone();
        retry.agent_execution_id = Some(retry_agent);
        assert!(
            admit_provider_context(&pool, &retry, &Value::Null)
                .await
                .is_err(),
            "retry with a new execution ID cannot restore revoked role source rights"
        );
        let mut unrelated = request.clone();
        unrelated.input_manifest = None;
        assert!(
            admit_provider_context(&pool, &unrelated, &Value::Null)
                .await
                .is_err(),
            "an unrelated allowed package cannot grant access to restricted workspace projections"
        );
        assert!(admit_provider_context(&pool, &request, &Value::Null)
            .await
            .is_err());
        assert!(admit_provider_context(&pool, &request, &Value::Null)
            .await
            .is_err());
        let released: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1",
        )
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            released, 2,
            "only the mediated cache and the authorized second recipient may release"
        );
        let projection = review_context::readback_json(&pool, run).await?;
        assert_eq!(projection["delivery"]["review_package_status"], "held");
        assert_eq!(
            projection["delivery"]["review_package_reason_code"],
            "required_source_access_denied"
        );
        assert_eq!(
            projection["delivery"]["review_package_authorization_count"],
            5
        );
        assert!(
            projection["delivery"]["review_package_authorization_duration_ms"]
                .as_f64()
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn review_context_foreign_engine_handoff_is_rejected() {
        let run = RunId::new();
        let handoff = crate::review_context_handoff::WriterHandoff {
            schema_version: "review_context_handoff_v1".into(),
            run_id: RunId::new(),
            stage_execution_id: "stage".into(),
            review_pass_id: "pass".into(),
            accepted_generation: 1,
            accepted_review_generation: 1,
            inputs: vec![],
            reconstructed_sources: vec![],
            transition: None,
        };
        assert!(add_handoff_sources(
            run,
            "stage",
            &serde_json::to_value(handoff).unwrap(),
            &mut BTreeMap::new()
        )
        .is_err());
    }
    #[test]
    fn review_context_qualified_sources_cannot_collapse_or_cross_items() -> Result<()> {
        let run = RunId::new();
        let a = SourceReference {
            run_id: run,
            name: "review-a".into(),
            producing_generation: 1,
            source_sha256: "a".repeat(64),
        };
        let b = SourceReference {
            run_id: run,
            name: "review-b".into(),
            producing_generation: 2,
            source_sha256: "b".repeat(64),
        };
        let origins = BTreeMap::from([("local-id".into(), vec![a.clone(), b.clone()])]);
        let criterion = |source: &SourceReference| {
            serde_json::from_value::<ReviewCriterion>(json!({
                "criterion_id":"local-id","required":true,
                "sources":[{"source":source,"selector":{"type":"json_pointer","pointer":""}}],
                "source_issue_ids":[{"source":source,"issue_id":"local-id"}]
            }))
            .unwrap()
        };
        assert!(validate_criterion_coverage(
            &json!({"id":"a","source_issue_ids":["local-id"]}),
            &[criterion(&a)],
            &origins
        )
        .is_err());
        let item = json!({"id":"a","source_issue_ids":[{"issue_id":"local-id","source":a}]});
        validate_criterion_coverage(&item, &[criterion(&a)], &origins)?;
        assert!(validate_criterion_coverage(&item, &[criterion(&b)], &origins).is_err());
        let merged = json!({"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","id":"merged","source_issue_ids":[{"issue_id":"local-id","source":a},{"issue_id":"local-id","source":b}]});
        assert!(validate_criterion_coverage(&merged, &[criterion(&a)], &origins).is_err());
        validate_criterion_coverage(&merged, &[criterion(&a), criterion(&b)], &origins)?;
        Ok(())
    }

    #[tokio::test]
    async fn review_context_first_accepted_backlog_readback_precedes_rereview() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let run = RunId::new();
        let idea = IdeaId::new();
        let stage = StageExecutionId::new();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(idea.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(stage.to_string()).bind(run.to_string()).execute(&pool).await?;
        let stage_id = stage.to_string();
        let initial = BTreeMap::from([
            ("proposal_current".into(), "accepted proposal".into()),
            (
                "source-review".into(),
                json!({"issues":[{"issue_id":"one","text":"small exact issue"}],"context":"x".repeat(70_000)}).to_string(),
            ),
        ]);
        let first = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage_id,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "initial",
                inputs: &[],
                outputs: &initial,
            },
        )
        .await?;
        let source_record = workflow_outputs::read_at(&pool, run, "source-review", first)
            .await?
            .unwrap();
        assert!(source_record.content.len() > 65_536);
        let issues = crate::review_context_handoff::source_issues(
            &crate::review_context_handoff::InputRef::from(&source_record),
            &serde_json::from_str(&source_record.content)?,
        )?;
        let corpus = BTreeMap::from([(
            "review_corpus_bundle_v2".into(),
            json!({"source_issues":issues}).to_string(),
        )]);
        let generation = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage_id,
                agent_execution_id: None,
                expected_generation: first,
                idempotency_key: "corpus",
                inputs: &[],
                outputs: &corpus,
            },
        )
        .await?;
        let corpus_record =
            workflow_outputs::read_at(&pool, run, "review_corpus_bundle_v2", generation)
                .await?
                .unwrap();
        let backlog=BTreeMap::from([("score_lift_backlog".into(),json!({"review_pass_id":"first-pass","review_corpus_ref":{"producing_generation":generation,"source_sha256":corpus_record.sha256},"items":[{"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","id":"merged","source_issue_ids":["one"]},{"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","id":"sibling","source_issue_ids":["one"]}]}).to_string())]);
        let accepted = workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage_id,
                agent_execution_id: None,
                expected_generation: generation,
                idempotency_key: "backlog",
                inputs: &[],
                outputs: &backlog,
            },
        )
        .await?;
        let mut tx = pool.begin().await?;
        register_accepted_backlog_tx(&mut tx, run, accepted, &backlog).await?;
        record_author_coverage_tx(&mut tx,run,&BTreeMap::from([("proposal_feedback_coverage".into(),json!({"source_review_pass_id":"first-pass","backlog_items_addressed":[],"backlog_items_deferred":["merged"],"backlog_items_unresolved":[],"backlog_items_disputed":[]}).to_string())])).await?;
        tx.commit().await?;
        let view = review_context::readback(&pool, run).await?;
        assert_eq!(view.passes.len(), 1);
        assert_eq!(view.passes[0].answered_item_count, 1);
        assert_eq!(view.passes[0].verified_item_count, 0);
        assert_eq!(view.passes[0].reopened_item_count, 0);
        let evidence = &view.passes[0].scope_plan.items[0].criteria[0].sources[0];
        assert_eq!(
            evidence.selector,
            domain::review_context::EvidenceSelector::JsonPointer {
                pointer: "/issues/0".into()
            }
        );
        let fragment = domain::review_evidence::select_fragment(
            source_record.content.as_bytes(),
            &evidence.selector,
        )?;
        assert_eq!(
            serde_json::from_slice::<Value>(fragment)?,
            json!({"issue_id":"one","text":"small exact issue"})
        );
        assert!(fragment.len() < 128);
        let mut tampered: Value = serde_json::from_str(&backlog["score_lift_backlog"])?;
        tampered["review_corpus_ref"]["source_sha256"] = json!("0".repeat(64));
        let mut tx = pool.begin().await?;
        assert!(register_accepted_backlog_tx(
            &mut tx,
            run,
            accepted,
            &BTreeMap::from([("score_lift_backlog".into(), tampered.to_string())])
        )
        .await
        .is_err());
        tx.rollback().await?;
        assert_eq!(review_context::readback(&pool, run).await?, view);
        // A later aggregation explicitly advances an old item's criteria under
        // its original identity. Its omitted sibling and previous author answer
        // survive; the new current-pass envelope is distinct from that origin.
        async fn publish_again(
            pool: &sqlx::PgPool,
            run: RunId,
            stage: &str,
            key: &str,
            outputs: &BTreeMap<String, String>,
        ) -> Result<i64> {
            let current = workflow_outputs::current_generation(pool, run).await?;
            workflow_outputs::commit(
                pool,
                &workflow_outputs::CommitOutputs {
                    run_id: run,
                    stage_execution_id: stage,
                    agent_execution_id: None,
                    expected_generation: current,
                    idempotency_key: key,
                    inputs: &[],
                    outputs,
                },
            )
            .await
        }
        let next = publish_again(
            &pool,
            run,
            &stage_id,
            "next-source",
            &BTreeMap::from([
                (
                    "source-review".into(),
                    json!({"issues":[{"issue_id":"one","text":"new criterion evidence"}]})
                        .to_string(),
                ),
                (
                    "proposal_current".into(),
                    "accepted proposal revision two".into(),
                ),
            ]),
        )
        .await?;
        let next_source = workflow_outputs::read_at(&pool, run, "source-review", next)
            .await?
            .unwrap();
        let next_issues = crate::review_context_handoff::source_issues(
            &crate::review_context_handoff::InputRef::from(&next_source),
            &serde_json::from_str(&next_source.content)?,
        )?;
        let next_corpus = publish_again(
            &pool,
            run,
            &stage_id,
            "next-corpus",
            &BTreeMap::from([(
                "review_corpus_bundle_v2".into(),
                json!({"source_issues":next_issues}).to_string(),
            )]),
        )
        .await?;
        let next_corpus =
            workflow_outputs::read_at(&pool, run, "review_corpus_bundle_v2", next_corpus)
                .await?
                .unwrap();
        let next_reference = SourceReference {
            run_id: run,
            name: next_source.name.clone(),
            producing_generation: next_source.generation,
            source_sha256: next_source.sha256.clone(),
        };
        let criteria:Vec<Value>=["criterion-one","criterion-two"].iter().map(|id|json!({"criterion_id":id,"required":true,
            "sources":[{"source":next_reference,"selector":{"type":"json_pointer","pointer":"/issues/0"}}],
            "source_issue_ids":[{"source":next_reference,"issue_id":"one"}]})).collect();
        let continued=BTreeMap::from([("score_lift_backlog".into(),json!({"review_pass_id":"second-pass",
            "review_corpus_ref":{"producing_generation":next_corpus.generation,"source_sha256":next_corpus.sha256},
            "items":[{"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","id":"merged","source_review_pass_id":"first-pass","item_revision":2,"previous_item_revision":1,"source_issue_ids":["one"],"criteria":criteria}]}).to_string())]);
        let accepted =
            publish_again(&pool, run, &stage_id, "continued-backlog", &continued).await?;
        let mut tx = pool.begin().await?;
        register_accepted_backlog_tx(&mut tx, run, accepted, &continued).await?;
        record_author_coverage_tx(&mut tx,run,&BTreeMap::from([("proposal_feedback_coverage".into(),json!({"source_review_pass_id":"second-pass",
            "backlog_items_addressed":["merged"],"backlog_items_deferred":[],"backlog_items_unresolved":[],"backlog_items_disputed":[]}).to_string())])).await?;
        tx.commit().await?;
        let next_view = review_context::readback(&pool, run).await?;
        let origin = next_view
            .passes
            .iter()
            .find(|pass| pass.source_review_pass_id == "first-pass")
            .unwrap();
        assert_eq!(
            origin.scope_plan.items.len(),
            2,
            "omitted origin sibling must remain"
        );
        let merged = origin
            .scope_plan
            .items
            .iter()
            .find(|item| item.item_id == "merged")
            .unwrap();
        assert_eq!(merged.item_revision, 2);
        assert_eq!(merged.previous_item_revision, Some(1));
        assert_eq!(merged.criteria.len(), 2);
        assert_eq!(
            origin.answered_item_count, 1,
            "new author response must not duplicate the original item's count"
        );
        assert_eq!(origin.verified_item_count, 0);
        assert!(next_view
            .passes
            .iter()
            .find(|pass| pass.source_review_pass_id == "second-pass")
            .unwrap()
            .scope_plan
            .items
            .is_empty());
        let versioned = review_context::readback_json(&pool, run).await?;
        let old = versioned["item_revisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["item_id"] == "merged" && item["item_revision"] == 1)
            .unwrap();
        let current = versioned["item_revisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["item_id"] == "merged" && item["item_revision"] == 2)
            .unwrap();
        assert_eq!(current["previous_item_revision"], old["item_revision"]);
        assert_eq!(old["criteria"].as_array().unwrap().len(), 1);
        assert_eq!(current["criteria"].as_array().unwrap().len(), 2);
        Ok(())
    }
}

#[cfg(test)]
mod workspace_tests;
