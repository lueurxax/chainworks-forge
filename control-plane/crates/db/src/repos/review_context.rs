//! Durable P113 decisions. The engine is the assignment authority. All `_tx`
//! writes must share its immediate acceptance transaction: an invalid decision
//! therefore rolls back its output publication, state and events together.
mod accepted_index;
pub mod accepted_list_normalization;
mod decisions;
mod capture;
pub use capture::capture;
mod delivery;
pub mod measurements;
pub mod reviewer_assignments;
mod readback;
pub mod snapshot;
mod validation;

use std::collections::BTreeSet;

use anyhow::Result;
use domain::ids::RunId;
use domain::review_context::*;
use sqlx::PgConnection;

pub use decisions::accept_decision_tx;
pub use delivery::{readback_json, readback_json_conn};
pub use readback::{readback, readback_conn};
pub use validation::{proposal_is_current, verify_source_metadata_tx, verify_source_tx};

/// Frozen plans at each origin head for internal assignment and aggregation.
pub async fn current_scope_plans_conn(
    conn: &mut PgConnection,
    run: RunId,
) -> Result<std::collections::BTreeMap<String, ReviewerScopePlan>> {
    let mut rows = sqlx::query_scalar::<_, String>(
        "SELECT p.payload_json FROM review_context_heads h JOIN review_scope_plans p
         USING(run_id,source_review_pass_id,review_pass_id) WHERE h.run_id=$1",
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
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
) -> Result<()> {
    let payload = serde_json::to_string(plan)?;
    let prior: Option<String> = sqlx::query_scalar(
        "SELECT payload_json FROM review_scope_plans WHERE run_id=$1 AND source_review_pass_id=$2 AND review_pass_id=$3",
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
         USING(run_id,source_review_pass_id,review_pass_id) WHERE h.run_id=$1 AND h.source_review_pass_id=$2",
    ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).fetch_optional(&mut *conn).await?;
    if current.is_some_and(|generation| generation > plan.reviewed_proposal.producing_generation) {
        return Err(ReviewContextError::RevisionConflict.into());
    }
    for item in &plan.items {
        let body = serde_json::to_string(item)?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM review_item_revisions WHERE run_id=$1 AND source_review_pass_id=$2 AND item_id=$3 AND item_revision=$4",
        ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&item.item_id)
            .bind(item.item_revision).fetch_optional(&mut *conn).await?;
        if let Some(existing) = existing {
            if existing != body {
                return Err(ReviewContextError::RevisionConflict.into());
            }
        } else {
            let previous: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(item_revision) FROM review_item_revisions WHERE run_id=$1 AND source_review_pass_id=$2 AND item_id=$3",
            ).bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&item.item_id)
                .fetch_one(&mut *conn).await?;
            if item.previous_item_revision != previous
                || previous.is_some_and(|p| p >= item.item_revision)
            {
                return Err(ReviewContextError::RevisionConflict.into());
            }
            sqlx::query("INSERT INTO review_item_revisions VALUES ($1,$2,$3,$4,$5)")
                .bind(plan.run_id.to_string())
                .bind(&plan.source_review_pass_id)
                .bind(&item.item_id)
                .bind(item.item_revision)
                .bind(body)
                .execute(&mut *conn)
                .await?;
        }
    }
    sqlx::query("INSERT INTO review_scope_plans VALUES ($1,$2,$3,$4,$5)")
        .bind(plan.run_id.to_string())
        .bind(&plan.source_review_pass_id)
        .bind(&plan.review_pass_id)
        .bind(plan.reviewed_proposal.producing_generation)
        .bind(payload)
        .execute(&mut *conn)
        .await?;
    for assignment in &plan.assignments {
        for owner in &assignment.owners {
            sqlx::query("INSERT INTO review_criterion_assignments VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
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
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS source_review_pass_id, ($3)::text AS review_pass_id
), changed AS (
    UPDATE review_context_heads SET review_pass_id=excluded.review_pass_id
    FROM proposed excluded WHERE (review_context_heads.run_id=excluded.run_id AND review_context_heads.source_review_pass_id=excluded.source_review_pass_id) RETURNING 1
), added AS (
    INSERT INTO review_context_heads (run_id,source_review_pass_id,review_pass_id)
    SELECT excluded.run_id,excluded.source_review_pass_id,excluded.review_pass_id FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_context_heads WHERE (review_context_heads.run_id=excluded.run_id AND review_context_heads.source_review_pass_id=excluded.source_review_pass_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
        .bind(plan.run_id.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id)
        .execute(&mut *conn).await?;
    accepted_index::index_plan_tx(conn,plan).await?;
    Ok(())
}

/// Author coverage counts an item once, including a deferred or disputed answer.
/// The author disposition itself remains in the immutable coverage output.
pub async fn record_author_answers_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    source_review_pass_id: &str,
    item_ids: &[String],
) -> Result<()> {
    if source_review_pass_id.trim().is_empty() || item_ids.iter().any(|id| id.trim().is_empty()) {
        return Err(ReviewContextError::Invalid("author answer").into());
    }
    for item_id in item_ids.iter().collect::<BTreeSet<_>>() {
        sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS source_review_pass_id, ($3)::text AS item_id
)
INSERT INTO review_author_answers (run_id,source_review_pass_id,item_id)
    SELECT excluded.run_id,excluded.source_review_pass_id,excluded.item_id FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_author_answers WHERE (review_author_answers.run_id=excluded.run_id AND review_author_answers.source_review_pass_id=excluded.source_review_pass_id AND review_author_answers.item_id=excluded.item_id))")
            .bind(run_id.to_string())
            .bind(source_review_pass_id)
            .bind(item_id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Reconstruct only one accepted plan from its stored decisions. The caller
/// supplies the writer transaction. The usual revision and source checks
/// apply even if the derived membership index was lost entirely.
pub async fn rebuild_accepted_plan_tx(
    tx: &mut crate::writer::QueuedTransaction,
    run: RunId,
    source_pass: &str,
    pass: &str,
) -> Result<()> {
    let plan = load_plan(tx, run, source_pass, pass).await?;
    anyhow::ensure!(plan.run_id == run && plan.source_review_pass_id == source_pass
        && plan.review_pass_id == pass, ReviewContextError::IntegrityMismatch);
    accepted_index::index_plan_tx(tx, &plan).await
}

async fn load_plan(
    conn: &mut PgConnection,
    run: RunId,
    source_pass: &str,
    pass: &str,
) -> Result<ReviewerScopePlan> {
    let body: String = sqlx::query_scalar("SELECT payload_json FROM review_scope_plans WHERE run_id=$1 AND source_review_pass_id=$2 AND review_pass_id=$3")
        .bind(run.to_string()).bind(source_pass).bind(pass).fetch_optional(conn).await?
        .ok_or(ReviewContextError::NotFound)?;
    Ok(serde_json::from_str(&body)?)
}

// Heads are used only for the status reducer and identity. Retain the full
// basis and exact evidence exclusively in the immutable decision history.
fn status_decision(body: &[u8]) -> Result<ReviewItemDecisionV1> {
    let mut decision: ReviewItemDecisionV1 = serde_json::from_slice(body)?;
    for result in &mut decision.criterion_results {
        result.basis.clear();
        result.evidence.clear();
    }
    Ok(decision)
}

async fn current_decisions(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
    item: Option<&ReviewItemRevision>,
) -> Result<Vec<ReviewItemDecisionV1>> {
    let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT convert_to(d.payload_json,'UTF8') FROM review_decision_heads h
         JOIN review_item_decisions d USING(run_id,issuer_key,decision_id) WHERE h.run_id=",
    );
    query
        .push_bind(plan.run_id.to_string())
        .push(" AND h.source_review_pass_id=")
        .push_bind(&plan.source_review_pass_id)
        .push(" AND h.review_pass_id=")
        .push_bind(&plan.review_pass_id);
    if let Some(item) = item {
        query
            .push(" AND h.item_id=")
            .push_bind(&item.item_id)
            .push(" AND h.item_revision=")
            .push_bind(item.item_revision);
    }
    query.push(" ORDER BY h.issuer_key");
    let mut rows = query.build_query_scalar::<Vec<u8>>().fetch(conn);
    let mut result = Vec::new();
    while let Some(body) = futures_util::TryStreamExt::try_next(&mut rows).await? {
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
