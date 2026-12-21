use super::*;

/// The accepted item index changes atomically with the canonical plan/decision.
/// It contains no speculative candidate, FTS result or backend-dependent body.
pub(super) async fn index_plan_tx(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
) -> Result<()> {
    let scope = super::readback::effective_scope(conn, plan, None).await?;
    for item in &plan.items {
        index_effective_item_tx(conn, plan, item, &scope).await?;
    }
    Ok(())
}

pub(super) async fn index_item_tx(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
    item: &ReviewItemRevision,
    _decisions: &[ReviewItemDecisionV1],
) -> Result<()> {
    let scope = super::readback::effective_scope(conn, plan, Some(item)).await?;
    index_effective_item_tx(conn, plan, item, &scope).await
}
async fn index_effective_item_tx(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
    item: &ReviewItemRevision,
    scope: &super::readback::EffectiveScope,
) -> Result<()> {
    let sources = accepted_sources(conn, plan, item, scope).await?;
    let body = serde_json::to_string(item)?;
    let hash = crate::evidence_spool::sha256_hex(body.as_bytes());
    let run = plan.run_id.to_string();
    let result = sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT base.run_id::text AS run_id, base.source_review_pass_id::text AS source_review_pass_id, base.review_pass_id::text AS review_pass_id, base.proposal_generation::bigint AS proposal_generation, base.item_id::text AS item_id, base.item_revision::bigint AS item_revision, base.status::text AS status, base.legacy_item_json::text AS legacy_item_json, base.sources_json::text AS sources_json, base.revision_sha256::text AS revision_sha256 FROM (SELECT $1,$2,$3,$4,$5,$6,$7,'',$8,$9
         WHERE EXISTS(SELECT 1 FROM review_item_revisions
                      WHERE run_id=$1 AND source_review_pass_id=$2 AND item_id=$5
                        AND item_revision=$6 AND payload_json=$10)) AS base(run_id,source_review_pass_id,review_pass_id,proposal_generation,item_id,item_revision,status,legacy_item_json,sources_json,revision_sha256)
), changed AS (
    UPDATE review_storage_accepted_items SET status=excluded.status, sources_json=excluded.sources_json
    FROM proposed excluded WHERE ((review_storage_accepted_items.run_id=excluded.run_id AND review_storage_accepted_items.source_review_pass_id=excluded.source_review_pass_id AND review_storage_accepted_items.review_pass_id=excluded.review_pass_id AND review_storage_accepted_items.item_id=excluded.item_id AND review_storage_accepted_items.item_revision=excluded.item_revision)) AND (review_storage_accepted_items.revision_sha256=excluded.revision_sha256
           AND review_storage_accepted_items.legacy_item_json=''
           AND review_storage_accepted_items.normalization_error IS NULL) RETURNING 1
), added AS (
    INSERT INTO review_storage_accepted_items (run_id,source_review_pass_id,review_pass_id,proposal_generation,item_id,item_revision,status,legacy_item_json,sources_json,revision_sha256)
    SELECT excluded.run_id,excluded.source_review_pass_id,excluded.review_pass_id,excluded.proposal_generation,excluded.item_id,excluded.item_revision,excluded.status,excluded.legacy_item_json,excluded.sources_json,excluded.revision_sha256 FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_storage_accepted_items WHERE (review_storage_accepted_items.run_id=excluded.run_id AND review_storage_accepted_items.source_review_pass_id=excluded.source_review_pass_id AND review_storage_accepted_items.review_pass_id=excluded.review_pass_id AND review_storage_accepted_items.item_id=excluded.item_id AND review_storage_accepted_items.item_revision=excluded.item_revision)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added",
    )
    .bind(run)
    .bind(&plan.source_review_pass_id)
    .bind(&plan.review_pass_id)
    .bind(plan.reviewed_proposal.producing_generation)
    .bind(&item.item_id)
    .bind(item.item_revision)
    .bind(status_text(item_status(
        item,
        &scope.assignments,
        &scope.decisions,
    )))
    .bind(serde_json::to_string(&sources)?)
    .bind(hash)
    .bind(body)
    .execute(conn)
    .await?;
    anyhow::ensure!(
        result.rows_affected() == 1,
        "accepted_list_revision_integrity"
    );
    Ok(())
}

pub(super) async fn accepted_sources(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
    item: &ReviewItemRevision,
    scope: &super::readback::EffectiveScope,
) -> Result<Vec<SourceReference>> {
    let mut sources = vec![plan.reviewed_proposal.clone()];
    collect(&serde_json::to_value(item)?, &mut sources);
    for decision in scope
        .decisions
        .iter()
        .filter(|d| d.item_id == item.item_id && d.item_revision == item.item_revision)
    {
        let (body, publication): (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT convert_to(payload_json,'UTF8'),convert_to(publication_json,'UTF8') FROM review_item_decisions
             WHERE run_id=$1 AND issuer_key=$2 AND decision_id=$3 AND source_review_pass_id=$4
               AND review_pass_id=$5 AND item_id=$6 AND item_revision=$7"
        )
        .bind(plan.run_id.to_string())
        .bind(decision.issuer.owner_key())
        .bind(&decision.decision_id)
        .bind(&plan.source_review_pass_id)
        .bind(&scope.review_pass_id)
        .bind(&item.item_id)
        .bind(item.item_revision)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(ReviewContextError::IntegrityMismatch)?;
        collect(
            &serde_json::from_slice::<serde_json::Value>(&body)?,
            &mut sources,
        );
        let source: SourceReference = serde_json::from_slice(&publication)?;
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    Ok(sources)
}

pub(super) fn collect(value: &serde_json::Value, sources: &mut Vec<SourceReference>) {
    if let Ok(source) = serde_json::from_value::<SourceReference>(value.clone()) {
        if !sources.contains(&source) {
            sources.push(source);
        }
    } else {
        match value {
            serde_json::Value::Object(values) => {
                for value in values.values() {
                    collect(value, sources)
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    collect(value, sources)
                }
            }
            _ => {}
        }
    }
}
