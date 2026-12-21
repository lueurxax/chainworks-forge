use super::*;

async fn pending(pool: &PgPool, id: &str, run: RunId) {
    pending_kind(pool, id, run, WorkItemKind::AdvanceRun).await;
}

async fn pending_kind(pool: &PgPool, id: &str, run: RunId, kind: WorkItemKind) {
    let due = Utc::now() - chrono::Duration::seconds(3);
    enqueue(
        pool,
        &WorkItem {
            id: id.into(),
            kind,
            payload_json: serde_json::json!({"run_id": run}).to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run),
            stage_id: None,
            created_at: due,
            scheduled_at: due,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn advance_claim_skips_busy_run_and_releases_fence_only_after_completion() {
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let busy = RunId::new();
    pending(&pool, "first", busy).await;
    pending(&pool, "same-run", busy).await;
    pending(&pool, "other-run", RunId::new()).await;
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "first"
    );
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "other-run",
        "pending same-run advancement must not overlap a durable running coordinator"
    );
    assert!(claim_next_non_invoke(&pool).await.unwrap().is_none());
    complete(&pool, "first").await.unwrap();
    let next = claim_next_non_invoke(&pool).await.unwrap().unwrap();
    assert_eq!(next.id, "same-run");
    assert_eq!(
        next.attempt_count, 1,
        "skipped items must not spend an attempt"
    );
}

#[tokio::test]
async fn advance_claim_is_bounded_across_independent_claimers_without_blocking_other_work() {
    let root = tempfile::tempdir().unwrap();
    let url = format!("{}", root.path().join("queue.db").display());
    let pool = crate::pg_fixture::open(&url).await.unwrap();
    let peer = crate::session_store::peer(&pool, 3).await.unwrap();
    let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
    crate::writer::register_shared_writer(&pool, writer.clone())
        .await
        .unwrap();
    for i in 0..10 {
        pending(&pool, &format!("advance-{i}"), RunId::new()).await;
    }
    for _ in 0..4 {
        let (left, right) =
            tokio::join!(claim_next_non_invoke(&pool), claim_next_non_invoke(&peer));
        assert!(left.unwrap().is_some());
        assert!(right.unwrap().is_some());
    }
    assert!(
        claim_next_non_invoke(&pool).await.unwrap().is_none(),
        "eight durable coordinators must fill capacity, including claims by another worker"
    );
    let due = Utc::now() - chrono::Duration::seconds(3);
    enqueue(
        &pool,
        &WorkItem {
            id: "other-work".into(),
            kind: WorkItemKind::StewardAnalysis,
            payload_json: "{}".into(),
            status: WorkItemStatus::Pending,
            run_id: None,
            stage_id: None,
            created_at: due,
            scheduled_at: due,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "other-work"
    );
    complete(&pool, "advance-0").await.unwrap();
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "advance-8"
    );
    writer.shutdown().await;
}

#[tokio::test]
async fn advance_claim_cannot_evade_same_run_fence_with_a_different_queue_run_id() {
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let run = RunId::new();
    pending(&pool, "first", run).await;
    pending(&pool, "mismatched-row", RunId::new()).await;
    sqlx::query("UPDATE work_items SET payload_json=$1 WHERE id='mismatched-row'")
        .bind(serde_json::json!({"run_id":run}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    claim_next_non_invoke(&pool).await.unwrap().unwrap();
    assert!(
        claim_next_non_invoke(&pool).await.unwrap().is_none(),
        "the payload target is the orchestrator's run and must share the durable fence"
    );
}

#[tokio::test]
async fn advance_claim_fences_payload_target_against_legacy_column_target() {
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let target = RunId::new();
    pending(&pool, "native", RunId::new()).await;
    sqlx::query("UPDATE work_items SET payload_json=$1 WHERE id='native'")
        .bind(serde_json::json!({"run_id":target}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    pending_kind(&pool, "legacy", target, WorkItemKind::SettleStage).await;
    sqlx::query("UPDATE work_items SET payload_json=$1 WHERE id='legacy'")
        .bind(serde_json::json!({"run_id":RunId::new()}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "native"
    );
    assert!(
        claim_next_non_invoke(&pool).await.unwrap().is_none(),
        "the native payload target and legacy queue target must share the same run fence"
    );
}

#[tokio::test]
async fn advance_claim_serializes_legacy_coordinators_in_both_directions() {
    for (first, next) in [
        (WorkItemKind::AdvanceRun, WorkItemKind::SettleStage),
        (WorkItemKind::TriggerNextStage, WorkItemKind::AdvanceRun),
    ] {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let run = RunId::new();
        pending_kind(&pool, "first", run, first).await;
        pending_kind(&pool, "same-run", run, next).await;
        pending(&pool, "other-run", RunId::new()).await;
        assert_eq!(
            claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
            "first"
        );
        assert_eq!(
            claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
            "other-run",
            "legacy and native coordination for one run must retain mutual exclusion"
        );
    }
}

#[tokio::test]
async fn advance_claim_drains_for_global_repair_before_admitting_more_coordinators() {
    let pool = crate::pg_fixture::registered("").await.unwrap();
    pending(&pool, "active", RunId::new()).await;
    claim_next_non_invoke(&pool).await.unwrap().unwrap();
    pending_kind(&pool, "repair", RunId::new(), WorkItemKind::StartupRepair).await;
    pending(&pool, "after-repair", RunId::new()).await;
    assert!(
        claim_next_non_invoke(&pool).await.unwrap().is_none(),
        "global recovery must drain live coordination, and due repair must prevent replenishment"
    );
    complete(&pool, "active").await.unwrap();
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "repair"
    );
    assert!(
        claim_next_non_invoke(&pool).await.unwrap().is_none(),
        "recovery can rewrite all running claims and must exclude native coordination"
    );
    complete(&pool, "repair").await.unwrap();
    assert_eq!(
        claim_next_non_invoke(&pool).await.unwrap().unwrap().id,
        "after-repair"
    );
}

#[tokio::test]
async fn advance_claim_excludes_same_run_projection_and_continuation_work() {
    for kind in [
        WorkItemKind::RebuildProjection,
        WorkItemKind::ProcessContinuation,
    ] {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let run = RunId::new();
        pending(&pool, "active", run).await;
        claim_next_non_invoke(&pool).await.unwrap().unwrap();
        pending_kind(&pool, "same-run", run, kind.clone()).await;
        if kind == WorkItemKind::ProcessContinuation {
            // Production continuations carry their run in payload_json.
            sqlx::query("UPDATE work_items SET run_id=NULL WHERE id='same-run'")
                .execute(&pool)
                .await
                .unwrap();
        }
        assert!(
            claim_next_non_invoke(&pool).await.unwrap().is_none(),
            "non-provider work must retain its old same-run serialization"
        );
    }
}

#[tokio::test]
async fn advance_claim_fences_independent_restored_stores_with_identical_queue_ids() {
    let root = tempfile::tempdir().unwrap();
    let url_a = format!("{}", root.path().join("a.sqlite").display());
    let url_b = format!("{}", root.path().join("b.sqlite").display());
    let a = crate::pg_fixture::open(&url_a).await.unwrap();
    let a_peer = crate::session_store::peer(&a, 3).await.unwrap();
    let b = crate::pg_fixture::open(&url_b).await.unwrap();
    let wa = std::sync::Arc::new(crate::writer::DbWriter::new(a.clone()));
    let wb = std::sync::Arc::new(crate::writer::DbWriter::new(b.clone()));
    crate::writer::register_shared_writer(&a, wa.clone())
        .await
        .unwrap();
    crate::writer::register_shared_writer(&b, wb.clone())
        .await
        .unwrap();
    let run = RunId::new();
    pending(&a, "restored-advance", run).await;
    pending(&b, "restored-advance", run).await;
    let owners_a = crate::writer::owner::AdvanceClaims::default();
    let owners_b = crate::writer::owner::AdvanceClaims::default();
    owners_a
        .capture(claim_next_non_invoke(&a))
        .await
        .unwrap()
        .unwrap();
    // Same physical database, different pool: the owner must still protect it.
    let shared = super::requeue_stale_running_advance_items(
        &a_peer,
        Utc::now() + chrono::Duration::minutes(10),
        Utc::now(),
        "same-store-probe",
    )
    .await
    .unwrap();
    // A restored copy can contain the very same IDs and claim attempt. It must
    // neither replace nor participate in the first physical store's owner.
    let b_claim = owners_b.capture(claim_next_non_invoke(&b)).await.unwrap();
    drop(owners_b);
    let protected = super::requeue_stale_running_advance_items(
        &a_peer,
        Utc::now() + chrono::Duration::minutes(10),
        Utc::now(),
        "other-store-probe",
    )
    .await
    .unwrap();
    drop(owners_a);
    wa.shutdown().await;
    wb.shutdown().await;
    assert_eq!(
        shared, 0,
        "another pool for one database bypassed its live owner"
    );
    assert!(
        b_claim.is_some(),
        "an independent restored store was blocked by the first store's runtime fence"
    );
    assert_eq!(
        protected, 0,
        "a copied queue identity replaced the original store's live owner"
    );
}
