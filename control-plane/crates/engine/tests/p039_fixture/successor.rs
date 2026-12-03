use db::repos::{run_continuations as continuations, runs};
use domain::{ids::RunId, run::Run};
use engine::run_carry_forward::{
    preview::PreparedPlan, CarryForwardFinalizer, ManifestV1, PreparationJob, PreparationLane,
};
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

pub(super) async fn prepare(
    pool: &SqlitePool,
    source_run: RunId,
    prepared: PreparedPlan,
    owned: PathBuf,
    caller: &str,
    reason: &str,
) -> continuations::Continuation {
    let op = continuations::reserve_checked(
        pool,
        &continuations::Reservation {
            source_run_id: source_run.to_string(),
            caller_fingerprint: caller.into(),
            caller_request_id: Uuid::new_v4().to_string(),
            intent_sha256: "a".repeat(64),
            plan_ref: "plan.json".into(),
            plan_sha256: prepared
                .plan()
                .plan_sha256
                .as_str()
                .trim_start_matches("sha256:")
                .into(),
            target_ref: "target.json".into(),
            source_witness_sha256: prepared
                .source_witness()
                .semantic_sha256
                .as_str()
                .trim_start_matches("sha256:")
                .into(),
            reason: reason.into(),
        },
        &owned,
    )
    .await
    .unwrap();
    let finalizer = Arc::new(CarryForwardFinalizer::new(prepared).unwrap());
    let lane = PreparationLane::new(pool.clone());
    let op = lane
        .try_submit(PreparationJob::new(
            Uuid::parse_str(&op.operation_id).unwrap(),
            finalizer.workspace(),
            owned,
            finalizer,
        ))
        .unwrap()
        .wait()
        .await
        .unwrap();
    lane.shutdown().await.unwrap();
    op
}

pub(super) async fn activate(
    pool: &SqlitePool,
    op: &continuations::Continuation,
    manifest: &ManifestV1,
) -> Run {
    let mut tx = pool.begin().await.unwrap();
    db::repos::run_continuation_inputs::insert_tx(&mut tx, op, &manifest.inputs)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    continuations::activate(
        pool,
        &op.operation_id,
        op.version,
        op.manifest_sha256.as_deref().unwrap(),
        &manifest.successor,
    )
    .await
    .unwrap();
    runs::find_by_id(pool, manifest.successor.id)
        .await
        .unwrap()
        .unwrap()
}
