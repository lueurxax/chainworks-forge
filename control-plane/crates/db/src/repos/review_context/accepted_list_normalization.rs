//! Migration 140 keeps legacy memberships readable until each local canonical
//! revision and its frozen acceptance provenance have been verified.
use anyhow::{ensure, Result};
use domain::review_context::{item_status, ReviewContextError, ReviewerScopePlan, SourceReference};
use sqlx::{PgConnection, PgPool};

use super::{accepted_index, readback, status_text};
use crate::{evidence_spool::sha256_hex, writer::begin_repository_transaction};

#[derive(Default, Debug)]
pub struct NormalizationProgress {
    pub examined: usize,
    pub normalized: usize,
    pub held: usize,
    pub complete: bool,
}

pub(crate) type MembershipKey = (String, String, String, String, i64);

#[derive(sqlx::FromRow)]
struct Legacy {
    proposal_generation: i64,
    status: String,
    sources_json: Vec<u8>,
    legacy_item_json: Vec<u8>,
    canonical: Option<Vec<u8>>,
    plan_generation: Option<i64>,
    plan: Option<Vec<u8>>,
    normalization_error: Option<String>,
}

async fn legacy_row(conn: &mut PgConnection, key: &MembershipKey) -> Result<Option<Legacy>> {
    Ok(sqlx::query_as(
        "SELECT a.proposal_generation,a.status,convert_to(a.sources_json,'UTF8') AS sources_json,
                convert_to(a.legacy_item_json,'UTF8') AS legacy_item_json,a.normalization_error,
                convert_to(r.payload_json,'UTF8') AS canonical,p.proposal_generation AS plan_generation,
                convert_to(p.payload_json,'UTF8') AS plan
         FROM review_storage_accepted_items a
         LEFT JOIN review_item_revisions r USING(run_id,source_review_pass_id,item_id,item_revision)
         LEFT JOIN review_scope_plans p USING(run_id,source_review_pass_id,review_pass_id)
         WHERE a.run_id=$1 AND a.source_review_pass_id=$2 AND a.review_pass_id=$3 AND a.item_id=$4
           AND a.item_revision=$5 AND a.revision_sha256 IS NULL",
    )
    .bind(&key.0)
    .bind(&key.1)
    .bind(&key.2)
    .bind(&key.3)
    .bind(key.4)
    .fetch_optional(conn)
    .await?)
}

pub(crate) mod postgres;

struct Frozen {
    plan: ReviewerScopePlan,
    item: domain::review_context::ReviewItemRevision,
    sources: Vec<SourceReference>,
}

fn frozen(key: &MembershipKey, row: &Legacy) -> std::result::Result<Frozen, &'static str> {
    let Some(canonical) = &row.canonical else {
        return Err("missing_revision");
    };
    if canonical != &row.legacy_item_json {
        return Err("revision_bytes");
    }
    let Some(raw_plan) = row
        .plan
        .as_deref()
        .and_then(|p| serde_json::from_slice::<serde_json::Value>(p).ok())
    else {
        return Err("membership_plan");
    };
    let Some(frozen_item) = raw_plan["items"].as_array().and_then(|items| {
        items.iter().find(|i| {
            i["item_id"].as_str() == Some(&key.3) && i["item_revision"].as_i64() == Some(key.4)
        })
    }) else {
        return Err("membership_item");
    };
    // A typed round trip can discard fields from a different schema. Compare
    // the complete frozen JSON value before interpreting the current contract.
    if serde_json::from_slice::<serde_json::Value>(canonical)
        .ok()
        .as_ref()
        != Some(frozen_item)
    {
        return Err("membership_item");
    }
    let Ok(plan) = serde_json::from_value::<ReviewerScopePlan>(raw_plan) else {
        return Err("membership_plan");
    };
    if plan.run_id.to_string() != key.0
        || plan.source_review_pass_id != key.1
        || plan.review_pass_id != key.2
        || row.plan_generation != Some(row.proposal_generation)
        || plan.reviewed_proposal.run_id != plan.run_id
        || plan.reviewed_proposal.producing_generation != row.proposal_generation
    {
        return Err("membership_plan");
    }
    let Some(item) = plan
        .items
        .iter()
        .find(|i| i.item_id == key.3 && i.item_revision == key.4)
    else {
        return Err("membership_item");
    };
    if item.run_id != plan.run_id || item.source_review_pass_id != key.1 {
        return Err("membership_item");
    }
    let Ok(sources) = serde_json::from_slice::<Vec<SourceReference>>(&row.sources_json) else {
        return Err("membership_sources");
    };
    Ok(Frozen {
        item: item.clone(),
        plan,
        sources,
    })
}

/// SQL/availability errors propagate so a transient failure never marks a row
/// as damaged. Only deterministic mismatches produce a durable reason code.
async fn inspect(
    conn: &mut PgConnection,
    key: &MembershipKey,
    row: &Legacy,
) -> Result<std::result::Result<String, &'static str>> {
    let Frozen {plan,item,sources}=match frozen(key,row) {
        Ok(v) => v,
        Err(reason) => return Ok(Err(reason)),
    };
    let item=&item;
    let canonical=row.canonical.as_deref().expect("checked by frozen");
    // Compare against this pass's accepted decision dependencies. Aggregate
    // resolution uses the frozen current-at-acceptance decisions of that pass.
    // Keep the stored source order and status bytes unchanged.
    let scope = readback::effective_scope(conn, &plan, Some(item)).await?;
    if status_text(item_status(item, &scope.assignments, &scope.decisions)) != row.status {
        return Ok(Err("membership_status"));
    }
    let expected = accepted_index::accepted_sources(conn, &plan, item, &scope).await?;
    if sources.len() != expected.len() || !expected.iter().all(|s| sources.contains(s)) {
        return Ok(Err("membership_sources"));
    }
    for source in sources {
        if source.run_id != plan.run_id || source.validate().is_err() {
            return Ok(Err("source_identity"));
        }
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_output_versions v
             JOIN workflow_output_generations g USING(run_id,generation)
             JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
             WHERE v.run_id=$1 AND v.name=$2 AND v.generation=$3 AND v.sha256=$4)",
        )
        .bind(&key.0)
        .bind(source.name)
        .bind(source.producing_generation)
        .bind(source.source_sha256)
        .fetch_one(&mut *conn)
        .await?;
        if !present {
            return Ok(Err("source_identity"));
        }
    }
    Ok(Ok(sha256_hex(canonical)))
}

async fn verdict(
    conn: &mut PgConnection,
    key: &MembershipKey,
    row: &Legacy,
) -> Result<std::result::Result<String, &'static str>> {
    match inspect(conn, key, row).await {
        Err(err)
            if err.is::<serde_json::Error>()
                || matches!(
                    err.downcast_ref::<ReviewContextError>(),
                    Some(ReviewContextError::IntegrityMismatch)
                ) =>
        {
            Ok(Err("membership_provenance"))
        }
        result => result,
    }
}

// Read-only verification during rolling migration, including quarantined open.
// A concurrent replacement never authorizes another row under the old sources.
pub(crate) async fn readable_legacy(
    pool: &PgPool,
    key: &MembershipKey,
    body: &str,
    sources: &str,
    status: &str,
    generation: i64,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let row = legacy_row(&mut tx, key).await?;
    let verified = if let Some(row) = row {
        row.normalization_error.is_none()
            && row.legacy_item_json == body.as_bytes()
            && row.sources_json == sources.as_bytes()
            && row.status == status
            && row.proposal_generation == generation
            && verdict(&mut tx, key, &row).await?.is_ok()
    } else {
        // The worker may have finished between the listing query and this
        // read. It switched exactly these bytes and metadata, or this is stale.
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM review_storage_accepted_items WHERE run_id=$1 AND
             source_review_pass_id=$2 AND review_pass_id=$3 AND item_id=$4 AND item_revision=$5
             AND revision_sha256=$6 AND sources_json=$7 AND status=$8 AND proposal_generation=$9)",
        )
        .bind(&key.0)
        .bind(&key.1)
        .bind(&key.2)
        .bind(&key.3)
        .bind(key.4)
        .bind(sha256_hex(body.as_bytes()))
        .bind(sources)
        .bind(status)
        .bind(generation)
        .fetch_one(&mut *tx)
        .await?
    };
    tx.commit().await?;
    Ok(verified)
}

async fn apply(conn: &mut PgConnection, key: &MembershipKey, row: &Legacy) -> Result<bool> {
    let (hash, error) = match verdict(conn, key, row).await? {
        Ok(hash) => (Some(hash), None),
        Err(reason) => (None, Some(reason)),
    };
    let changed = sqlx::query(
        "UPDATE review_storage_accepted_items SET legacy_item_json=CASE WHEN $1 THEN '' ELSE legacy_item_json END,revision_sha256=$2,normalization_error=$3
         WHERE run_id=$4 AND source_review_pass_id=$5 AND review_pass_id=$6 AND item_id=$7 AND item_revision=$8
           AND revision_sha256 IS NULL AND normalization_error IS NULL AND convert_to(legacy_item_json,'UTF8')=$9
           AND status=$10 AND convert_to(sources_json,'UTF8')=$11 AND proposal_generation=$12"
    ).bind(error.is_none()).bind(hash).bind(error).bind(&key.0).bind(&key.1).bind(&key.2).bind(&key.3).bind(key.4)
        .bind(&row.legacy_item_json).bind(&row.status).bind(&row.sources_json).bind(row.proposal_generation)
        .execute(conn).await?.rows_affected();
    ensure!(changed == 1, "accepted_list_normalization_changed");
    Ok(error.is_none())
}

pub(super) async fn before_decision(conn: &mut PgConnection, key: MembershipKey) -> Result<()> {
    if let Some(row) = legacy_row(conn, &key).await? {
        ensure!(
            row.normalization_error.is_none() && apply(conn, &key, &row).await?,
            "accepted_list_revision_integrity"
        );
    }
    Ok(())
}

pub async fn step(pool: &PgPool, limit: usize) -> Result<NormalizationProgress> {
    ensure!(limit > 0, "invalid_normalization_limit");
    let mut progress = NormalizationProgress::default();
    for _ in 0..limit.min(32) {
        // One membership per writer lease. Cursor + verification + replacement
        // commit together. Restart and competing workers re-read the live key.
        let mut tx =
            begin_repository_transaction(pool, "review_storage.normalize_accepted_list").await?;
        let (cursor,complete): (String,bool) = sqlx::query_as(
            "SELECT key_json,complete=1 FROM review_storage_list_normalization_cursor WHERE singleton=1"
        ).fetch_one(&mut **tx).await?;
        if complete {
            tx.commit().await?;
            progress.complete = true;
            break;
        }
        let previous: MembershipKey = serde_json::from_str(&cursor)?;
        let key: Option<MembershipKey> = sqlx::query_as(
            "SELECT run_id,source_review_pass_id,review_pass_id,item_id,item_revision FROM review_storage_accepted_items
             WHERE (run_id,source_review_pass_id,review_pass_id,item_id,item_revision)>($1,$2,$3,$4,$5)
             ORDER BY run_id,source_review_pass_id,review_pass_id,item_id,item_revision LIMIT 1"
        ).bind(previous.0).bind(previous.1).bind(previous.2).bind(previous.3).bind(previous.4)
            .fetch_optional(&mut **tx).await?;
        let Some(key) = key else {
            sqlx::query(
                "UPDATE review_storage_list_normalization_cursor SET complete=1 WHERE singleton=1",
            )
            .execute(&mut **tx)
            .await?;
            tx.commit().await?;
            progress.complete = true;
            break;
        };
        progress.examined += 1;
        if let Some(row) = legacy_row(&mut tx, &key).await? {
            if row.normalization_error.is_none() && apply(&mut tx, &key, &row).await? {
                progress.normalized += 1;
            } else {
                progress.held += 1;
            }
        }
        sqlx::query(
            "UPDATE review_storage_list_normalization_cursor SET key_json=$1 WHERE singleton=1",
        )
        .bind(serde_json::to_string(&key)?)
        .execute(&mut **tx)
        .await?;
        tx.commit().await?;
    }
    Ok(progress)
}
