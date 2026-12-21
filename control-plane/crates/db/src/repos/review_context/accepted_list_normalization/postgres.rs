//! Inline memberships exist only in the isolated historical comparison.
//! Validate them inside the same read snapshot as the authorized page.
use super::{
    accepted_index, frozen, item_status, status_text, Frozen, Legacy, MembershipKey,
    ReviewerScopePlan, SourceReference,
};
use anyhow::Result;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;

async fn plan_at(
    pg: &mut PgConnection,
    store: &str,
    key: &MembershipKey,
    pass: &str,
    generation: i64,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT facts->>'payload_json' FROM public.publication_guards
         WHERE store_id=$1 AND relation='control_review_scope_plans' AND identity=$2
           AND facts->>'run_id'=$3 AND facts->>'source_review_pass_id'=$4
           AND facts->>'review_pass_id'=$5 AND (facts->>'proposal_generation')::bigint=$6",
    )
    .bind(store)
    .bind(serde_json::to_string(&(&key.0, &key.1, pass))?)
    .bind(&key.0)
    .bind(&key.1)
    .bind(pass)
    .bind(generation)
    .fetch_optional(pg)
    .await?)
}

#[derive(sqlx::FromRow)]
struct Decision {
    issuer: String,
    id: String,
    receipt: Option<String>,
    body: Option<String>,
    publication: Option<String>,
}

// Never treat a missing decision as an empty assignment. The left join
// retains a dangling head/event so the membership is withheld.
async fn decisions(
    pg: &mut PgConnection,
    store: &str,
    key: &MembershipKey,
    pass: &str,
    aggregate: bool,
) -> Result<Vec<Decision>> {
    Ok(sqlx::query_as(
        "SELECT h.facts->>'issuer_key' issuer,h.facts->>'decision_id' id,
                d.facts->>'receipt_json' receipt,d.facts->>'payload_json' body,
                d.facts->>'publication_json' publication
         FROM public.publication_guards h
         LEFT JOIN public.publication_guards d ON d.store_id=h.store_id
           AND d.relation='control_review_item_decisions' AND d.facts->>'run_id'=$2
           AND d.facts->>'issuer_key'=h.facts->>'issuer_key'
           AND d.facts->>'decision_id'=h.facts->>'decision_id'
           AND d.facts->>'source_review_pass_id'=$3 AND d.facts->>'review_pass_id'=$4
           AND d.facts->>'item_id'=$5 AND (d.facts->>'item_revision')::bigint=$6
         WHERE h.store_id=$1 AND h.relation=$7 AND h.facts->>'run_id'=$2
           AND h.facts->>'source_review_pass_id'=$3 AND h.facts->>'review_pass_id'=$4
           AND h.facts->>'item_id'=$5 AND (h.facts->>'item_revision')::bigint=$6
         ORDER BY (h.facts->>'issuer_key') COLLATE \"C\",(h.facts->>'event_id')::bigint DESC",
    )
    .bind(store)
    .bind(&key.0)
    .bind(&key.1)
    .bind(pass)
    .bind(&key.3)
    .bind(key.4)
    .bind(if aggregate {
        "control_review_item_events"
    } else {
        "control_review_decision_heads"
    })
    .fetch_all(pg)
    .await?)
}

fn validates(
    frozen: &Frozen,
    scope: Option<&ReviewerScopePlan>,
    aggregate: bool,
    rows: Vec<Decision>,
    status: &str,
) -> Option<bool> {
    let Frozen {
        plan,
        item,
        sources,
    } = frozen;
    let mut expected = vec![plan.reviewed_proposal.clone()];
    accepted_index::collect(&serde_json::to_value(item).ok()?, &mut expected);
    let mut current = BTreeSet::new();
    let mut selected = Vec::new();
    for row in rows {
        if aggregate {
            // Validate every event, including superseded decisions. Only the
            // latest current-at-acceptance decision by each issuer counts.
            let receipt: Value = serde_json::from_str(row.receipt.as_deref()?).ok()?;
            if !receipt["is_current_revision"].as_bool()? {
                continue;
            }
            if !current.insert(row.issuer.clone()) {
                continue;
            }
        } else if !current.insert(row.issuer.clone()) {
            return None;
        }
        let raw = row.body.as_deref()?;
        let decision = super::super::status_decision(raw.as_bytes()).ok()?;
        if decision.run_id != plan.run_id
            || decision.source_review_pass_id != plan.source_review_pass_id
            || decision.review_pass_id != scope?.review_pass_id
            || decision.item_id != item.item_id
            || decision.item_revision != item.item_revision
            || decision.decision_id != row.id
            || decision.issuer.owner_key() != row.issuer
            || decision.reviewed_proposal != plan.reviewed_proposal
        {
            return None;
        }
        accepted_index::collect(&serde_json::from_str(raw).ok()?, &mut expected);
        let publication: SourceReference =
            serde_json::from_str(row.publication.as_deref()?).ok()?;
        if !expected.contains(&publication) {
            expected.push(publication)
        }
        selected.push(decision);
    }
    let assignments = scope.map(|p| p.assignments.as_slice()).unwrap_or_default();
    Some(
        status_text(item_status(item, assignments, &selected)) == status
            && sources.len() == expected.len()
            && expected.iter().all(|s| sources.contains(s))
            && sources
                .iter()
                .all(|s| s.run_id == plan.run_id && s.validate().is_ok()),
    )
}

pub(crate) async fn readable(
    pg: &mut PgConnection,
    store: &str,
    key: &MembershipKey,
    body: &str,
    sources: &str,
    status: &str,
    generation: i64,
) -> Result<bool> {
    let Some(raw) = plan_at(pg, store, key, &key.2, generation).await? else {
        return Ok(false);
    };
    let row = Legacy {
        proposal_generation: generation,
        status: status.to_owned(),
        sources_json: sources.as_bytes().to_vec(),
        legacy_item_json: body.as_bytes().to_vec(),
        canonical: Some(body.as_bytes().to_vec()),
        plan_generation: Some(generation),
        plan: Some(raw.into_bytes()),
        normalization_error: None,
    };
    let Ok(data) = frozen(key, &row) else {
        return Ok(false);
    };
    let origin = key.2.strip_prefix("accepted:");
    let prior;
    let scope = match origin {
        None => Some(&data.plan),
        Some(pass) if pass == key.1 => None,
        Some(pass) => {
            let raw = plan_at(pg, store, key, pass, generation).await?;
            match raw {
                None => None,
                Some(raw) => {
                    let Ok(plan) = serde_json::from_str::<ReviewerScopePlan>(&raw) else {
                        return Ok(false);
                    };
                    if plan.run_id != data.plan.run_id
                        || plan.source_review_pass_id != key.1
                        || plan.review_pass_id != pass
                    {
                        return Ok(false);
                    }
                    prior = plan;
                    (prior.reviewed_proposal == data.plan.reviewed_proposal).then_some(&prior)
                }
            }
        }
    };
    let rows = if let Some(scope) = scope {
        decisions(pg, store, key, &scope.review_pass_id, origin.is_some()).await?
    } else {
        Vec::new()
    };
    if validates(&data, scope, origin.is_some(), rows, status) != Some(true) {
        return Ok(false);
    }
    // The full P113 traversal is independently required by the list reader.
    // Bind each original reference to its version, generation and stage too.
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS(
           SELECT 1 FROM jsonb_to_recordset($3::jsonb)
             AS r(name text, producing_generation bigint, source_sha256 text)
           WHERE NOT EXISTS(
             SELECT 1 FROM public.workflow_output_versions v
             JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
             JOIN public.publication_guards s ON s.store_id=g.store_id AND s.relation='stage_executions'
               AND s.identity=g.stage_execution_id AND s.facts->>'id'=s.identity AND s.facts->>'run_id'=g.run_id
             WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=r.name
               AND v.generation=r.producing_generation AND v.sha256=r.source_sha256))"
    ).bind(store).bind(&key.0).bind(serde_json::to_string(&data.sources)?).fetch_one(pg).await?)
}
