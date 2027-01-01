//! Native receipts retain the same server-owned review snapshot as readback.
//! An immutable system publication carries its exact source edges; the copied
//! receipt body is never used by readers as an authority for source access.
use super::*;
use db::repos::review_context;
use domain::review_context::SourceReference;
use serde_json::Value;

pub(super) async fn snapshot_for_run(
    pool: &PgPool,
    run: &domain::run::Run,
) -> Result<Option<Value>> {
    if !crate::command_handler::compile_run_plan_from_snapshot(run)?
        .is_some_and(|plan| crate::review_context_handoff::enabled(&plan))
    {
        return Ok(None);
    }
    let capture = Box::pin(review_context::capture(pool, run.id)).await?;
    Ok(Some(Box::pin(capture.freeze(pool)).await?))
}

/// Only engine-built snapshots establish provenance. A paged receipt binds the
/// same complete source set as its original projection inside the publication transaction.
pub(crate) async fn receipt_sources(
    conn: &mut sqlx::PgConnection,
    run: RunId,
    receipt: &crate::release::DeliveryReceipt,
) -> Result<Vec<SourceReference>> {
    let snapshot = receipt
        .review_context
        .as_ref()
        .context("missing review context receipt snapshot")?;
    if snapshot["representation"] == "paged_json_v1" {
        let digest = snapshot["snapshot_sha256"]
            .as_str()
            .context("missing frozen snapshot digest")?;
        review_context::snapshot::frozen_sources(conn, run, digest).await
    } else {
        review_context::snapshot::snapshot_sources(run, snapshot)
    }
}
