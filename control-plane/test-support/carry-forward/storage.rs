use db::repos::run_continuations::{self as continuations, Continuation, Reservation};

pub(super) fn reservation(source_run_id: String, reason: &str) -> Reservation {
    Reservation {
        source_run_id,
        caller_fingerprint: "operator".into(),
        caller_request_id: uuid::Uuid::new_v4().to_string(),
        intent_sha256: "a".repeat(64),
        plan_ref: "plan.json".into(),
        plan_sha256: "b".repeat(64),
        target_ref: "target.json".into(),
        source_witness_sha256: "c".repeat(64),
        reason: reason.into(),
    }
}

// Finish a claimed fixture step through the same repository transactions as the worker.
pub(super) async fn finish_preparation(
    pool: &sqlx::SqlitePool,
    operation_id: &str,
    generation: i64,
    step: &str,
    manifest: &str,
) -> Continuation {
    continuations::begin_step(pool, operation_id, generation, step, "{}", "owned")
        .await
        .unwrap();
    continuations::finish_step(pool, operation_id, generation, step, &"d".repeat(64))
        .await
        .unwrap();
    continuations::mark_prepared(pool, operation_id, generation, manifest, &"d".repeat(64))
        .await
        .unwrap()
}
