//! Durable P113 decisions. The engine is the assignment authority. All `_tx`
//! writes must share its immediate acceptance transaction: an invalid decision
//! therefore rolls back its output publication, state and events together.
mod decisions;
mod capture;
pub use capture::capture;
mod delivery;
pub mod measurements;
mod readback;
pub mod snapshot;
mod validation;

use std::collections::BTreeSet;

use anyhow::Result;
use domain::ids::RunId;
use domain::review_context::*;
use sqlx::SqliteConnection;

pub use decisions::accept_decision_tx;
pub use delivery::{readback_json, readback_json_conn};
pub use readback::{readback, readback_conn};
pub use validation::{proposal_is_current, verify_source_tx};

/// Frozen plans at each origin head for internal assignment and aggregation.
pub async fn current_scope_plans_conn(
    conn: &mut SqliteConnection,
    run: RunId,
) -> Result<std::collections::BTreeMap<String, ReviewerScopePlan>> {
    let mut rows = sqlx::query_scalar::<_, String>(
        "SELECT p.payload_json FROM review_context_heads h JOIN review_scope_plans p
         USING(run_id,source_review_pass_id,review_pass_id) WHERE h.run_id=?",
    )
    .bind(run.to_string())
    .fetch(conn);
    let mut plans = std::collections::BTreeMap::new();
    while let Some(body) = futures_util::TryStreamExt::try_next(&mut rows).await? {
        let plan: ReviewerScopePlan = serde_json::from_str(&body)?;
        plans.insert(plan.source_review_pass_id.clone(), plan);
    }
    Ok(plans)
}

/// Accept only a server-validated selection/assignment. This method is not an
/// agent-facing command; the engine checks the frozen selected reviewer plan.
pub async fn accept_scope_plan_tx(
    conn: &mut SqliteConnection,
    plan: &ReviewerScopePlan,
) -> Result<()> {
    let payload = serde_json::to_string(plan)?;
    let prior: Option<String> = sqlx::query_scalar(
        "SELECT payload_json FROM review_scope_plans WHERE run_id=? AND source_review_pass_id=? AND review_pass_id=?",
    ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id)
        .fetch_optional(&mut *conn).await?;
    if let Some(prior) = prior {
        return if prior == payload {
            Ok(())
        } else {
            Err(ReviewContextError::ReplayConflict.into())
        };
    }
    validation::validate_plan(conn, plan).await?;
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT p.proposal_generation FROM review_context_heads h JOIN review_scope_plans p
         USING(run_id,source_review_pass_id,review_pass_id) WHERE h.run_id=? AND h.source_review_pass_id=?",
    ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).fetch_optional(&mut *conn).await?;
    if current.is_some_and(|generation| generation > plan.reviewed_proposal.producing_generation) {
        return Err(ReviewContextError::RevisionConflict.into());
    }
    for item in &plan.items {
        let body = serde_json::to_string(item)?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM review_item_revisions WHERE run_id=? AND source_review_pass_id=? AND item_id=? AND item_revision=?",
        ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&item.item_id)
            .bind(item.item_revision).fetch_optional(&mut *conn).await?;
        if let Some(existing) = existing {
            if existing != body {
                return Err(ReviewContextError::RevisionConflict.into());
            }
        } else {
            let previous: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(item_revision) FROM review_item_revisions WHERE run_id=? AND source_review_pass_id=? AND item_id=?",
            ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&item.item_id)
                .fetch_one(&mut *conn).await?;
            if item.previous_item_revision != previous
                || previous.is_some_and(|p| p >= item.item_revision)
            {
                return Err(ReviewContextError::RevisionConflict.into());
            }
            sqlx::query("INSERT INTO review_item_revisions VALUES (?,?,?,?,?)")
                .bind(plan.run_id.to_string())
                .bind(&plan.source_review_pass_id)
                .bind(&item.item_id)
                .bind(item.item_revision)
                .bind(body)
                .execute(&mut *conn)
                .await?;
        }
    }
    sqlx::query("INSERT INTO review_scope_plans VALUES (?,?,?,?,?)")
        .bind(plan.run_id.to_string())
        .bind(&plan.source_review_pass_id)
        .bind(&plan.review_pass_id)
        .bind(plan.reviewed_proposal.producing_generation)
        .bind(payload)
        .execute(&mut *conn)
        .await?;
    for assignment in &plan.assignments {
        for owner in &assignment.owners {
            sqlx::query("INSERT INTO review_criterion_assignments VALUES (?,?,?,?,?,?,?,?)")
                .bind(plan.run_id.to_string())
                .bind(&plan.source_review_pass_id)
                .bind(&plan.review_pass_id)
                .bind(&assignment.item_id)
                .bind(assignment.item_revision)
                .bind(&assignment.criterion_id)
                .bind(owner.owner_key())
                .bind(serde_json::to_string(owner)?)
                .execute(&mut *conn)
                .await?;
        }
    }
    sqlx::query("INSERT INTO review_context_heads VALUES (?,?,?) ON CONFLICT(run_id,source_review_pass_id) DO UPDATE SET review_pass_id=excluded.review_pass_id")
        .bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id)
        .execute(&mut *conn).await?;
    Ok(())
}

/// Author coverage counts an item once, including a deferred or disputed answer.
/// The author disposition itself remains in the immutable coverage output.
pub async fn record_author_answers_tx(
    conn: &mut SqliteConnection,
    run_id: RunId,
    source_review_pass_id: &str,
    item_ids: &[String],
) -> Result<()> {
    if source_review_pass_id.trim().is_empty() || item_ids.iter().any(|id| id.trim().is_empty()) {
        return Err(ReviewContextError::Invalid("author answer").into());
    }
    for item_id in item_ids.iter().collect::<BTreeSet<_>>() {
        sqlx::query("INSERT OR IGNORE INTO review_author_answers VALUES (?,?,?)")
            .bind(run_id.to_string())
            .bind(source_review_pass_id)
            .bind(item_id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn load_plan(
    conn: &mut SqliteConnection,
    run: RunId,
    source_pass: &str,
    pass: &str,
) -> Result<ReviewerScopePlan> {
    let body: String = sqlx::query_scalar("SELECT payload_json FROM review_scope_plans WHERE run_id=? AND source_review_pass_id=? AND review_pass_id=?")
        .bind(run.to_string()).bind(source_pass).bind(pass).fetch_optional(conn).await?
        .ok_or(ReviewContextError::NotFound)?;
    Ok(serde_json::from_str(&body)?)
}

// Heads are used only for the status reducer and identity. Retain the full
// basis and exact evidence exclusively in the immutable decision history.
fn status_decision(body:&str)->Result<ReviewItemDecisionV1>{
    let mut decision:ReviewItemDecisionV1=serde_json::from_str(body)?;
    for result in &mut decision.criterion_results {
        result.basis=String::new();
        result.evidence=Vec::new();
    }
    Ok(decision)
}

async fn current_decisions(
    conn: &mut SqliteConnection,
    plan: &ReviewerScopePlan,
) -> Result<Vec<ReviewItemDecisionV1>> {
    let mut rows = sqlx::query_scalar::<_,String>(
        "SELECT d.payload_json FROM review_decision_heads h JOIN review_item_decisions d USING(run_id,issuer_key,decision_id)
         WHERE h.run_id=? AND h.source_review_pass_id=? AND h.review_pass_id=? ORDER BY h.issuer_key",
    ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id).fetch(conn);
    let mut result=Vec::new();
    while let Some(body)=futures_util::TryStreamExt::try_next(&mut rows).await? {
        result.push(status_decision(&body)?);
    }
    Ok(result)
}

fn status_text(status: ReviewItemStatus) -> &'static str {
    match status {
        ReviewItemStatus::Verified => "verified",
        ReviewItemStatus::Open => "open",
        ReviewItemStatus::Unverified => "unverified",
    }
}

fn parse_status(text: &str) -> Result<ReviewItemStatus> {
    match text {
        "verified" => Ok(ReviewItemStatus::Verified),
        "open" => Ok(ReviewItemStatus::Open),
        "unverified" => Ok(ReviewItemStatus::Unverified),
        _ => Err(ReviewContextError::Invalid("stored status").into()),
    }
}
