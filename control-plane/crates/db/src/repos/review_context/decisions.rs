use std::collections::BTreeSet;

use anyhow::Result;
use domain::review_context::*;
use sqlx::PgConnection;

use super::{current_decisions, load_plan, status_text, validation};

pub async fn accept_decision_tx(
    conn: &mut PgConnection,
    decision: &ReviewItemDecisionV1,
    publication: &SourceReference,
) -> Result<DecisionReceipt> {
    let payload = serde_json::to_string(decision)?;
    let publication_json = serde_json::to_string(publication)?;
    let owner = decision.issuer.owner_key();
    let run = decision.run_id.to_string();
    let replay: Option<(String, String, String)> = sqlx::query_as(
        "SELECT payload_json,publication_json,receipt_json FROM review_item_decisions WHERE run_id=$1 AND issuer_key=$2 AND decision_id=$3",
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
            "SELECT issuer_json FROM review_criterion_assignments WHERE run_id=$1 AND source_review_pass_id=$2
             AND review_pass_id=$3 AND item_id=$4 AND item_revision=$5 AND criterion_id=$6 AND owner_key=$7",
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
                 WHERE a.id=$1 AND s.run_id=$2 AND s.id=$3 AND (a.status='completed' OR
                 (a.status='running' AND EXISTS(SELECT 1 FROM artifact_source_generation_claims c JOIN work_items w
                  ON w.id=c.source_work_item_id WHERE c.agent_execution_id=a.id AND c.run_id=$2
                  AND c.stage_execution_id=s.id AND c.claim_state='active' AND c.superseding_work_item_id IS NULL
                  AND w.status='running' AND w.run_id=$2 AND w.kind='invoke_agent'
                  AND forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=a.id))))",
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
        "SELECT decision_id FROM review_decision_heads WHERE run_id=$1 AND source_review_pass_id=$2 AND review_pass_id=$3
         AND item_id=$4 AND item_revision=$5 AND issuer_key=$6",
    ).bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id)
        .bind(&decision.item_id).bind(decision.item_revision).bind(&owner).fetch_optional(&mut *conn).await?;
    if previous != decision.expected_previous_decision_id {
        return Err(ReviewContextError::PreviousDecisionConflict.into());
    }
    super::accepted_list_normalization::before_decision(conn, (
        run.clone(), plan.source_review_pass_id.clone(), plan.review_pass_id.clone(),
        item.item_id.clone(), item.item_revision,
    )).await?;
    let mut decisions = current_decisions(conn, &plan, Some(item)).await?;
    let before = item_status(item, &plan.assignments, &decisions);
    decisions.retain(|d| {
        d.item_id != decision.item_id
            || d.item_revision != decision.item_revision
            || d.issuer.owner_key() != owner
    });
    decisions.push(decision.clone());
    let status = item_status(item, &plan.assignments, &decisions);
    let current: String = sqlx::query_scalar("SELECT review_pass_id FROM review_context_heads WHERE run_id=$1 AND source_review_pass_id=$2")
        .bind(&run).bind(&decision.source_review_pass_id).fetch_one(&mut *conn).await?;
    let is_current_revision = current == decision.review_pass_id
        && validation::proposal_is_current(conn, &decision.reviewed_proposal).await?;
    let last: Option<String> = sqlx::query_scalar("SELECT status FROM review_item_last_states WHERE run_id=$1 AND source_review_pass_id=$2 AND item_id=$3 AND item_revision=$4")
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
    sqlx::query("INSERT INTO review_item_decisions VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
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
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS source_review_pass_id, ($3)::text AS review_pass_id, ($4)::text AS item_id, ($5)::bigint AS item_revision, ($6)::text AS issuer_key, ($7)::text AS decision_id
), changed AS (
    UPDATE review_decision_heads SET decision_id=excluded.decision_id
    FROM proposed excluded WHERE (review_decision_heads.run_id=excluded.run_id AND review_decision_heads.source_review_pass_id=excluded.source_review_pass_id AND review_decision_heads.review_pass_id=excluded.review_pass_id AND review_decision_heads.item_id=excluded.item_id AND review_decision_heads.item_revision=excluded.item_revision AND review_decision_heads.issuer_key=excluded.issuer_key) RETURNING 1
), added AS (
    INSERT INTO review_decision_heads (run_id,source_review_pass_id,review_pass_id,item_id,item_revision,issuer_key,decision_id)
    SELECT excluded.run_id,excluded.source_review_pass_id,excluded.review_pass_id,excluded.item_id,excluded.item_revision,excluded.issuer_key,excluded.decision_id FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_decision_heads WHERE (review_decision_heads.run_id=excluded.run_id AND review_decision_heads.source_review_pass_id=excluded.source_review_pass_id AND review_decision_heads.review_pass_id=excluded.review_pass_id AND review_decision_heads.item_id=excluded.item_id AND review_decision_heads.item_revision=excluded.item_revision AND review_decision_heads.issuer_key=excluded.issuer_key)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
        .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id)
        .bind(&decision.item_id).bind(decision.item_revision).bind(&owner).bind(&decision.decision_id).execute(&mut *conn).await?;
    if is_current_revision && status != ReviewItemStatus::Unverified {
        sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS source_review_pass_id, ($3)::text AS item_id, ($4)::bigint AS item_revision, ($5)::text AS status
), changed AS (
    UPDATE review_item_last_states SET status=excluded.status
    FROM proposed excluded WHERE (review_item_last_states.run_id=excluded.run_id AND review_item_last_states.source_review_pass_id=excluded.source_review_pass_id AND review_item_last_states.item_id=excluded.item_id AND review_item_last_states.item_revision=excluded.item_revision) RETURNING 1
), added AS (
    INSERT INTO review_item_last_states (run_id,source_review_pass_id,item_id,item_revision,status)
    SELECT excluded.run_id,excluded.source_review_pass_id,excluded.item_id,excluded.item_revision,excluded.status FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_item_last_states WHERE (review_item_last_states.run_id=excluded.run_id AND review_item_last_states.source_review_pass_id=excluded.source_review_pass_id AND review_item_last_states.item_id=excluded.item_id AND review_item_last_states.item_revision=excluded.item_revision)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
            .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.item_id).bind(decision.item_revision)
            .bind(status_text(status)).execute(&mut *conn).await?;
    }
    sqlx::query("INSERT INTO review_item_events (run_id,source_review_pass_id,review_pass_id,item_id,item_revision,issuer_key,decision_id,proposal_json,previous_status,status,reopened) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(&run).bind(&decision.source_review_pass_id).bind(&decision.review_pass_id).bind(&decision.item_id)
        .bind(decision.item_revision).bind(&owner).bind(&decision.decision_id).bind(serde_json::to_string(&decision.reviewed_proposal)?)
        .bind(status_text(before)).bind(status_text(status)).bind(i64::from(reopened)).execute(&mut *conn).await?;
    super::accepted_index::index_item_tx(conn,&plan,item,&decisions).await?;
    Ok(receipt)
}
