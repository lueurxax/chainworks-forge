use anyhow::Result;
use domain::{ids::RunId, review_context::*};
use sqlx::{Connection, Row, PgConnection, PgPool};

use super::{current_decisions, load_plan, parse_status, validation};

#[derive(Default)]
pub(super) struct EffectiveScope {
    pub(super) review_pass_id: String,
    pub(super) assignments: Vec<CriterionAssignment>,
    pub(super) decisions: Vec<ReviewItemDecisionV1>,
}

impl EffectiveScope {
    fn item(&self, item: &ReviewItemRevision) -> ReviewItemReadback {
        let assignments: Vec<_> = self
            .assignments
            .iter()
            .filter(|a| a.item_id == item.item_id && a.item_revision == item.item_revision)
            .cloned()
            .collect();
        let authority = (!assignments.is_empty()).then(|| ReviewItemAuthority {
            review_pass_id: self.review_pass_id.clone(),
            assignments,
            current_decisions: self
                .decisions
                .iter()
                .filter(|d| d.item_id == item.item_id && d.item_revision == item.item_revision)
                .map(|d| ReviewDecisionRef {
                    issuer_key: d.issuer.owner_key(),
                    decision_id: d.decision_id.clone(),
                })
                .collect(),
        });
        ReviewItemReadback {
            item_id: item.item_id.clone(),
            item_revision: item.item_revision,
            status: item_status(item, &self.assignments, &self.decisions),
            decision_authority: authority,
        }
    }
}

/// An aggregate replaces the backlog snapshot, but has no independent decision
/// authority. Its accepted:<stage> head and the reviewer's <stage> plan are
/// published by the reviewer fan-in and the subsequent aggregate, under the same
/// origin. Recover only exact, unchanged items from that frozen reviewer plan.
/// This also repairs reads of aggregate heads persisted by older builds.
pub(super) async fn effective_scope(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
    item: Option<&ReviewItemRevision>,
) -> Result<EffectiveScope> {
    let Some(review_pass) = plan.review_pass_id.strip_prefix("accepted:") else {
        return Ok(EffectiveScope {
            review_pass_id: plan.review_pass_id.clone(),
            assignments: plan.assignments.clone(),
            decisions: current_decisions(conn, plan, item).await?,
        });
    };
    if review_pass == plan.source_review_pass_id || plan.items.is_empty() {
        return Ok(EffectiveScope::default());
    }
    let previous: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT convert_to(payload_json,'UTF8') FROM review_scope_plans
         WHERE run_id=$1 AND source_review_pass_id=$2 AND review_pass_id=$3 AND proposal_generation=$4",
    )
    .bind(plan.run_id.to_string())
    .bind(&plan.source_review_pass_id)
    .bind(review_pass)
    .bind(plan.reviewed_proposal.producing_generation)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(previous) = previous else {
        return Ok(EffectiveScope::default());
    };
    let previous: ReviewerScopePlan = serde_json::from_slice(&previous)?;
    if previous.reviewed_proposal != plan.reviewed_proposal {
        return Ok(EffectiveScope::default());
    }
    if let Some(item) = item {
        // A damaged receipt makes the aggregate cut ambiguous for this
        // membership. Validate the JSON type before extracting the flag.
        let damaged: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM review_item_events e
             JOIN review_item_decisions d USING(run_id,issuer_key,decision_id)
             WHERE e.run_id=$1 AND e.source_review_pass_id=$2 AND e.review_pass_id=$3
               AND e.item_id=$4 AND e.item_revision=$5 AND
               CASE WHEN forge.valid_json(d.receipt_json) THEN
                 COALESCE(forge.field_type(d.receipt_json,'$.is_current_revision'),'') NOT IN ('true','false')
               ELSE TRUE END)"
        )
        .bind(plan.run_id.to_string())
        .bind(&plan.source_review_pass_id)
        .bind(review_pass)
        .bind(&item.item_id)
        .bind(item.item_revision)
        .fetch_one(&mut *conn).await?;
        if damaged {
            return Err(ReviewContextError::IntegrityMismatch.into());
        }
    }
    // A delayed decision on an old pass remains historical. Its CAS head can
    // supersede an earlier decision in that pass, so pick the last decision
    // accepted while that pass was current, in durable event order.
    let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "WITH ranked AS (
             SELECT d.run_id,d.issuer_key,d.decision_id,d.item_id,
                    ROW_NUMBER() OVER (PARTITION BY d.item_id,d.item_revision,d.issuer_key
                                       ORDER BY e.event_id DESC) AS position
             FROM review_item_decisions d JOIN review_item_events e USING(run_id,issuer_key,decision_id)
             WHERE d.run_id="
    );
    query
        .push_bind(plan.run_id.to_string())
        .push(" AND d.source_review_pass_id=")
        .push_bind(&plan.source_review_pass_id)
        .push(" AND d.review_pass_id=")
        .push_bind(review_pass);
    if let Some(item) = item {
        query
            .push(" AND d.item_id=")
            .push_bind(&item.item_id)
            .push(" AND d.item_revision=")
            .push_bind(item.item_revision);
    }
    query.push(
        " AND CASE forge.field(d.receipt_json,'$.is_current_revision') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(d.receipt_json,'$.is_current_revision')::bigint END=1
        ) SELECT convert_to(d.payload_json,'UTF8') FROM ranked r
          JOIN review_item_decisions d USING(run_id,issuer_key,decision_id)
          WHERE r.position=1 ORDER BY r.item_id,r.issuer_key",
    );
    let mut rows = query.build_query_scalar::<Vec<u8>>().fetch(conn);
    let mut decisions = Vec::new();
    while let Some(body) = futures_util::TryStreamExt::try_next(&mut rows).await? {
        decisions.push(super::status_decision(&body)?);
    }
    // The reducer matches immutable item_id + item_revision within this origin.
    Ok(EffectiveScope {
        review_pass_id: previous.review_pass_id,
        assignments: previous.assignments,
        decisions,
    })
}

/// A read transaction pins all current plans, decisions and counters together.
pub async fn readback(pool: &PgPool, run: RunId) -> Result<ReviewContextReadback> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let result = readback_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn readback_conn(
    conn: &mut PgConnection,
    run: RunId,
) -> Result<ReviewContextReadback> {
    let heads: Vec<(String, String)> = sqlx::query_as("SELECT source_review_pass_id,review_pass_id FROM review_context_heads WHERE run_id=$1 ORDER BY source_review_pass_id")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    let mut passes = Vec::new();
    for (source_pass, pass) in heads {
        let mut view = current_pass(conn, run, &source_pass, &pass).await?;
        let rows = sqlx::query("SELECT * FROM review_item_events WHERE run_id=$1 AND source_review_pass_id=$2 ORDER BY event_id")
            .bind(run.to_string()).bind(&source_pass).fetch_all(&mut *conn).await?;
        let history = rows.iter().map(event).collect::<Result<Vec<_>>>()?;
        let decision_rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT payload_json,publication_json,receipt_json FROM review_item_decisions WHERE run_id=$1 AND source_review_pass_id=$2 ORDER BY review_pass_id,issuer_key,decision_id",
        ).bind(run.to_string()).bind(&source_pass).fetch_all(&mut *conn).await?;
        let decision_history = decision_rows
            .iter()
            .map(|(decision, publication, receipt)| -> Result<_> {
                Ok(ReviewDecisionReadback {
                    decision: serde_json::from_str(decision)?,
                    publication: serde_json::from_str(publication)?,
                    receipt: serde_json::from_str(receipt)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        view.decisions = decision_history;
        view.history = history;
        passes.push(view);
    }
    Ok(ReviewContextReadback {
        schema_version: 1,
        run_id: run,
        passes,
    })
}

pub(super) fn event(r: &sqlx::postgres::PgRow) -> Result<ReviewItemEvent> {
    Ok(ReviewItemEvent {
        event_id: r.try_get("event_id")?,
        review_pass_id: r.try_get("review_pass_id")?,
        item_id: r.try_get("item_id")?,
        item_revision: r.try_get("item_revision")?,
        reviewed_proposal: serde_json::from_str(r.try_get("proposal_json")?)?,
        decision_id: r.try_get("decision_id")?,
        previous_status: parse_status(r.try_get("previous_status")?)?,
        status: parse_status(r.try_get("status")?)?,
        reopened: r.try_get::<i64, _>("reopened")? == 1,
    })
}

pub(super) async fn current_pass(
    conn: &mut PgConnection,
    run: RunId,
    source_pass: &str,
    pass: &str,
) -> Result<ReviewPassReadback> {
    let plan = load_plan(conn, run, source_pass, pass).await?;
    let is_current_revision =
        validation::proposal_is_current(conn, &plan.reviewed_proposal).await?;
    let scope = if is_current_revision {
        effective_scope(conn, &plan, None).await?
    } else {
        EffectiveScope::default()
    };
    let items: Vec<_> = plan.items.iter().map(|item| scope.item(item)).collect();
    let answered: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_author_answers WHERE run_id=$1 AND source_review_pass_id=$2",
    )
    .bind(run.to_string())
    .bind(&source_pass)
    .fetch_one(&mut *conn)
    .await?;
    let reopened_item_count = if is_current_revision {
        sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM review_item_events WHERE run_id=$1 AND source_review_pass_id=$2 AND reopened=1 AND forge.field(proposal_json,'$.name')=$3 AND forge.field(proposal_json,'$.producing_generation')::bigint=$4 AND forge.field(proposal_json,'$.source_sha256')=$5 AND forge.field(proposal_json,'$.run_id')=$6")
            .bind(run.to_string()).bind(source_pass).bind(&plan.reviewed_proposal.name).bind(plan.reviewed_proposal.producing_generation).bind(&plan.reviewed_proposal.source_sha256).bind(run.to_string()).fetch_one(&mut *conn).await? as u64
    } else {
        0
    };
    Ok(ReviewPassReadback {
        source_review_pass_id: source_pass.into(),
        review_pass_id: pass.into(),
        reviewed_proposal: plan.reviewed_proposal.clone(),
        is_current_revision,
        scope_plan: plan,
        decisions: Vec::new(),
        answered_item_count: answered as u64,
        verified_item_count: items
            .iter()
            .filter(|item| item.status == ReviewItemStatus::Verified)
            .count() as u64,
        reopened_item_count,
        items,
        history: Vec::new(),
    })
}
