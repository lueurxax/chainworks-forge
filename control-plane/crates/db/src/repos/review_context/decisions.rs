use std::collections::BTreeSet;

use anyhow::Result;
use domain::review_context::*;
use sqlx::SqliteConnection;

use super::{current_decisions, load_plan, status_text, validation};

pub async fn accept_decision_tx(
    conn: &mut SqliteConnection,
    decision: &ReviewItemDecisionV1,
    publication: &SourceReference,
) -> Result<DecisionReceipt> {
    let payload = serde_json::to_string(decision)?;
    let publication_json = serde_json::to_string(publication)?;
    let owner = decision.issuer.owner_key();
    let run = decision.run_id.to_string();
    let replay: Option<(String, String, String)> = sqlx::query_as(
        "SELECT payload_json,publication_json,receipt_json FROM review_item_decisions WHERE run_id=? AND issuer_key=? AND decision_id=?",
    ).bind(&run).bind(&owner).bind(&decision.decision_id).fetch_optional(&mut *conn).await?;
    if let Some((prior, source, receipt)) = replay {
        if prior != payload || source != publication_json {
            return Err(ReviewContextError::ReplayConflict.into());
        }
        return Ok(serde_json::from_str(&receipt)?);
    }
    if decision.schema_version != 1
        || decision.decision_id.trim().is_empty()
        || decision.run_id != publication.run_id
        || decision.item_revision < 1
    {
        return Err(ReviewContextError::Invalid("decision").into());
    }
    let plan = load_plan(
        conn,
        decision.run_id,
        &decision.source_review_pass_id,
        &decision.review_pass_id,
    )
    .await?;
    if decision.reviewed_proposal != plan.reviewed_proposal {
        return Err(ReviewContextError::RevisionConflict.into());
    }
    let item = plan
        .items
        .iter()
        .find(|item| {
            item.item_id == decision.item_id && item.item_revision == decision.item_revision
        })
        .ok_or(ReviewContextError::RevisionConflict)?;
    let mut result_ids = BTreeSet::new();
    for result in &decision.criterion_results {
        if !result_ids.insert(&result.criterion_id)
            || result.basis.trim().is_empty()
            || result.evidence.is_empty()
            || !item
                .criteria
                .iter()
                .any(|c| c.criterion_id == result.criterion_id)
        {
            return Err(ReviewContextError::Invalid("criterion result").into());
        }
        let assigned: Option<String> = sqlx::query_scalar(
            "SELECT issuer_json FROM review_criterion_assignments WHERE run_id=? AND source_review_pass_id=?
             AND review_pass_id=? AND item_id=? AND item_revision=? AND criterion_id=? AND owner_key=?",
        ).bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id)
            .bind(&decision.item_id).bind(decision.item_revision).bind(&result.criterion_id).bind(&owner)
            .fetch_optional(&mut *conn).await?;
        if assigned.as_deref() != Some(serde_json::to_string(&decision.issuer)?.as_str()) {
            return Err(ReviewContextError::UnauthorizedIssuer.into());
        }
        for evidence in &result.evidence {
            validation::validate_evidence(conn, decision.run_id, evidence).await?;
        }
    }
    // An empty result is a legitimate unverified decision only for an assigned owner.
    if !plan
        .assignments
        .iter()
        .filter(|a| a.item_id == decision.item_id && a.item_revision == decision.item_revision)
        .any(|a| a.owners.contains(&decision.issuer))
    {
        return Err(ReviewContextError::UnauthorizedIssuer.into());
    }
    let record = validation::verify_source_tx(conn, publication).await?;
    match &decision.issuer {
        DecisionIssuer::Reviewer { agent_execution_id } => {
            if record.agent_execution_id.as_deref() != Some(agent_execution_id.as_str()) {
                return Err(ReviewContextError::UnauthorizedIssuer.into());
            }
            // Settlement publishes while the claim is running. Outside settlement
            // only a completed selected execution's accepted output is eligible.
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id
                 WHERE a.id=?1 AND s.run_id=?2 AND s.id=?3 AND (a.status='completed' OR
                 (a.status='running' AND EXISTS(SELECT 1 FROM artifact_source_generation_claims c JOIN work_items w
                  ON w.id=c.source_work_item_id WHERE c.agent_execution_id=a.id AND c.run_id=?2
                  AND c.stage_execution_id=s.id AND c.claim_state='active' AND c.superseding_work_item_id IS NULL
                  AND w.status='running' AND w.run_id=?2 AND w.kind='invoke_agent'
                  AND json_extract(w.payload_json,'$.p058_claimed.agent_execution_id')=a.id))))",
            ).bind(agent_execution_id).bind(&run).bind(&record.stage_execution_id).fetch_one(&mut *conn).await?;
            if !valid {
                return Err(ReviewContextError::UnauthorizedIssuer.into());
            }
        }
        DecisionIssuer::Policy { result_receipt, .. } => {
            // The immutable policy result is separate from the decision bundle:
            // embedding the bundle's own digest inside itself is impossible.
            validation::verify_source_tx(conn, result_receipt).await?;
            if record.agent_execution_id.is_some() {
                return Err(ReviewContextError::UnauthorizedIssuer.into());
            }
        }
    }
    // The accepted bytes, not a separately supplied object, carry the decision.
    let json: serde_json::Value = serde_json::from_str(&record.content)?;
    let published: Vec<ReviewItemDecisionV1> = serde_json::from_value(
        json.get("review_item_decisions")
            .cloned()
            .ok_or(ReviewContextError::Invalid("decision publication"))?,
    )?;
    if !published.contains(decision) {
        return Err(ReviewContextError::Invalid("decision publication").into());
    }
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT decision_id FROM review_decision_heads WHERE run_id=? AND source_review_pass_id=? AND review_pass_id=?
         AND item_id=? AND item_revision=? AND issuer_key=?",
    ).bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id)
        .bind(&decision.item_id).bind(decision.item_revision).bind(&owner).fetch_optional(&mut *conn).await?;
    if previous != decision.expected_previous_decision_id {
        return Err(ReviewContextError::PreviousDecisionConflict.into());
    }
    let mut decisions = current_decisions(conn, &plan).await?;
    let before = item_status(item, &plan.assignments, &decisions);
    decisions.retain(|d| {
        d.item_id != decision.item_id
            || d.item_revision != decision.item_revision
            || d.issuer.owner_key() != owner
    });
    decisions.push(decision.clone());
    let status = item_status(item, &plan.assignments, &decisions);
    let current: String = sqlx::query_scalar("SELECT review_pass_id FROM review_context_heads WHERE run_id=? AND source_review_pass_id=?")
        .bind(&run).bind(&decision.source_review_pass_id).fetch_one(&mut *conn).await?;
    let is_current_revision = current == decision.review_pass_id
        && validation::proposal_is_current(conn, &decision.reviewed_proposal).await?;
    let last: Option<String> = sqlx::query_scalar("SELECT status FROM review_item_last_states WHERE run_id=? AND source_review_pass_id=? AND item_id=? AND item_revision=?")
        .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.item_id).bind(decision.item_revision)
        .fetch_optional(&mut *conn).await?;
    let reopened = is_current_revision
        && status == ReviewItemStatus::Open
        && last.as_deref() == Some("verified");
    let receipt = DecisionReceipt {
        decision_id: decision.decision_id.clone(),
        status,
        is_current_revision,
        reopened,
    };
    sqlx::query("INSERT INTO review_item_decisions VALUES (?,?,?,?,?,?,?,?,?,?)")
        .bind(&run)
        .bind(&owner)
        .bind(&decision.decision_id)
        .bind(&decision.source_review_pass_id)
        .bind(&decision.review_pass_id)
        .bind(&decision.item_id)
        .bind(decision.item_revision)
        .bind(payload)
        .bind(publication_json)
        .bind(serde_json::to_string(&receipt)?)
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO review_decision_heads VALUES (?,?,?,?,?,?,?) ON CONFLICT(run_id,source_review_pass_id,review_pass_id,item_id,item_revision,issuer_key) DO UPDATE SET decision_id=excluded.decision_id")
        .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id)
        .bind(&decision.item_id).bind(decision.item_revision).bind(&owner).bind(&decision.decision_id).execute(&mut *conn).await?;
    if is_current_revision && status != ReviewItemStatus::Unverified {
        sqlx::query("INSERT INTO review_item_last_states VALUES (?,?,?,?,?) ON CONFLICT(run_id,source_review_pass_id,item_id,item_revision) DO UPDATE SET status=excluded.status")
            .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.item_id).bind(decision.item_revision)
            .bind(status_text(status)).execute(&mut *conn).await?;
    }
    sqlx::query("INSERT INTO review_item_events (run_id,source_review_pass_id,review_pass_id,item_id,item_revision,issuer_key,decision_id,proposal_json,previous_status,status,reopened) VALUES (?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id).bind(&decision.item_id)
        .bind(decision.item_revision).bind(&owner).bind(&decision.decision_id).bind(serde_json::to_string(&decision.reviewed_proposal)?)
        .bind(status_text(before)).bind(status_text(status)).bind(reopened).execute(conn).await?;
    Ok(receipt)
}
