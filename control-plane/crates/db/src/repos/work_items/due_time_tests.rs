use super::*;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-11T13:41:56.500000000Z")
        .unwrap()
        .with_timezone(&Utc)
}

async fn pool() -> PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    crate::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await
    .unwrap();
    pool
}

async fn pending(pool: &PgPool, id: &str, kind: WorkItemKind, timestamp: &str) {
    let due = now() - chrono::Duration::seconds(3);
    enqueue(
        pool,
        &WorkItem {
            id: id.into(),
            kind,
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
    sqlx::query("UPDATE work_items SET scheduled_at=$1 WHERE id=$2")
        .bind(timestamp)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn due_time_pool_selector_releases_current_second_without_early_future() {
    let pool = pool().await;
    for (id, timestamp) in [
        ("nano-past", "2026-12-11T13:41:56.499999999Z"),
        ("micro-past", "2026-12-11T13:41:56.499999+00:00"),
        ("exact", "2026-12-11T13:41:56.500000000+00:00"),
        ("whole-past", "2026-12-11T13:41:56Z"),
        ("future-nano", "2026-12-11T13:41:56.500000001Z"),
        ("future-ms", "2026-12-11T13:41:56.900+00:00"),
        ("future-second", "2026-12-11T13:41:57Z"),
    ] {
        pending(&pool, id, WorkItemKind::InvokeAgent, timestamp).await;
    }
    let found = select_pending_invoke_agents_for_start(&pool, now(), 16)
        .await
        .unwrap();
    let mut ids = found
        .iter()
        .map(|item| item.id.as_str())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["exact", "micro-past", "nano-past", "whole-past"]);
    assert!(found.iter().all(|item| item.scheduled_at <= now()));
}

#[tokio::test]
async fn due_time_transaction_selector_pages_past_same_second_future_rows() {
    let pool = pool().await;
    // Fractional future rows sort before the already-due whole-second Z row.
    // A LIMIT applied before precise validation must not starve that due row.
    for i in 0..140 {
        pending(
            &pool,
            &format!("future-{i:03}"),
            WorkItemKind::InvokeAgent,
            "2026-12-11T13:41:56.500000001Z",
        )
        .await;
    }
    pending(
        &pool,
        "ready",
        WorkItemKind::InvokeAgent,
        "2026-12-11T13:41:56Z",
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    let found = select_pending_invoke_agents_for_start_tx(&mut tx, now(), 1)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "ready");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn due_time_invalid_timestamp_keeps_raw_data_without_starving_ready() {
    let pool = pool().await;
    pending(
        &pool,
        "invalid",
        WorkItemKind::InvokeAgent,
        "0-not-a-timestamp",
    )
    .await;
    pending(
        &pool,
        "ready",
        WorkItemKind::InvokeAgent,
        "2026-12-11T13:41:56Z",
    )
    .await;
    let found = select_pending_invoke_agents_for_start(&pool, now(), 1)
        .await
        .unwrap();
    assert_eq!(found[0].id, "ready");
    let row: (String, String, String) = sqlx::query_as(
        "SELECT scheduled_at,status,payload_json FROM work_items WHERE id='invalid'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        ("0-not-a-timestamp".into(), "pending".into(), "{}".into())
    );
}

#[tokio::test]
async fn due_time_claim_starts_exact_due_without_waiting_for_another_second() {
    let pool = pool().await;
    pending(
        &pool,
        "ready",
        WorkItemKind::StewardAnalysis,
        "2026-12-11T13:41:56.500000000Z",
    )
    .await;
    let item = claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
        .await
        .unwrap()
        .expect("already-due work must be claimable in this second");
    assert_eq!(item.id, "ready");
    assert_eq!(item.attempt_count, 1);
    let started: String = sqlx::query_scalar("SELECT started_at FROM work_items WHERE id='ready'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        DateTime::parse_from_rfc3339(&started)
            .unwrap()
            .with_timezone(&Utc),
        now()
    );
}

#[tokio::test]
async fn due_time_claim_skips_future_and_invalid_without_spending_an_attempt() {
    let pool = pool().await;
    pending(
        &pool,
        "invalid",
        WorkItemKind::StewardAnalysis,
        "0-not-a-timestamp",
    )
    .await;
    pending(
        &pool,
        "future",
        WorkItemKind::StewardAnalysis,
        "2026-12-11T13:41:56.500000001Z",
    )
    .await;
    pending(
        &pool,
        "ready",
        WorkItemKind::StewardAnalysis,
        "2026-12-11T13:41:56Z",
    )
    .await;
    let item = claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
        .await
        .unwrap()
        .expect("future or invalid rows must not hide a due row");
    assert_eq!(item.id, "ready");
    assert!(
        claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
            .await
            .unwrap()
            .is_none()
    );
    let untouched: Vec<(String, String, i64, String)> = sqlx::query_as(
        "SELECT id,status,attempt_count,scheduled_at FROM work_items WHERE id IN ('future','invalid') ORDER BY id",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(
        untouched,
        vec![
            (
                "future".into(),
                "pending".into(),
                0,
                "2026-12-11T13:41:56.500000001Z".into()
            ),
            (
                "invalid".into(),
                "pending".into(),
                0,
                "0-not-a-timestamp".into()
            ),
        ]
    );
}

#[tokio::test]
async fn due_time_future_startup_repair_does_not_fence_already_due_work() {
    let pool = pool().await;
    pending(
        &pool,
        "future-repair",
        WorkItemKind::StartupRepair,
        "2026-12-11T13:41:56.500000001Z",
    )
    .await;
    pending(
        &pool,
        "ready",
        WorkItemKind::StewardAnalysis,
        "2026-12-11T13:41:56Z",
    )
    .await;
    let item = claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
        .await
        .unwrap()
        .expect("future startup repair must not become an active fence");
    assert_eq!(item.id, "ready");
}

#[tokio::test]
async fn due_time_current_startup_repair_retains_global_fence() {
    let pool = pool().await;
    pending(
        &pool,
        "repair",
        WorkItemKind::StartupRepair,
        "2026-12-11T13:41:56.500000000Z",
    )
    .await;
    pending(
        &pool,
        "other",
        WorkItemKind::StewardAnalysis,
        "2026-12-11T13:41:55Z",
    )
    .await;
    let first = claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
        .await
        .unwrap()
        .expect("due repair must be admitted before unrelated work");
    assert_eq!(first.id, "repair");
    assert!(
        claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
            .await
            .unwrap()
            .is_none(),
        "running repair remains a global coordination fence"
    );
}

#[tokio::test]
async fn due_time_due_repair_with_bad_creation_timestamp_keeps_ordinary_advance_on_hold() {
    let pool = pool().await;
    pending(
        &pool,
        "repair",
        WorkItemKind::StartupRepair,
        "2026-12-11T13:41:55Z",
    )
    .await;
    sqlx::query("UPDATE work_items SET created_at='invalid-created' WHERE id='repair'")
        .execute(&pool)
        .await
        .unwrap();
    pending(
        &pool,
        "ordinary",
        WorkItemKind::AdvanceRun,
        "2026-12-11T13:41:55Z",
    )
    .await;
    let run = RunId::new();
    sqlx::query("UPDATE work_items SET run_id=$1,payload_json=$2 WHERE id='ordinary'")
        .bind(run.to_string())
        .bind(serde_json::json!({"run_id": run}).to_string())
        .execute(&pool)
        .await
        .unwrap();

    assert!(claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
        .await.unwrap().is_none(),
        "due startup repair is a durable global fence even when its creation timestamp needs operator repair");
    let rows: Vec<(String, String, i64, String, String)> = sqlx::query_as(
        "SELECT id,status,attempt_count,created_at,scheduled_at FROM work_items ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.1 == "pending" && row.2 == 0));
    let repair = rows.iter().find(|row| row.0 == "repair").unwrap();
    assert_eq!(repair.3, "invalid-created");
    assert_eq!(repair.4, "2026-12-11T13:41:55Z");
}

#[tokio::test]
async fn due_time_due_repair_with_unknown_schedule_keeps_ordinary_advance_on_hold() {
    let pool = pool().await;
    pending(&pool, "repair", WorkItemKind::StartupRepair, "0-invalid").await;
    pending(
        &pool,
        "ordinary",
        WorkItemKind::AdvanceRun,
        "2026-12-11T13:41:55Z",
    )
    .await;
    let run = RunId::new();
    sqlx::query("UPDATE work_items SET run_id=$1,payload_json=$2 WHERE id='ordinary'")
        .bind(run.to_string())
        .bind(serde_json::json!({"run_id": run}).to_string())
        .execute(&pool)
        .await
        .unwrap();

    assert!(
        claim_next_where_with_clock(&pool, "kind != 'invoke_agent'", now)
            .await
            .unwrap()
            .is_none(),
        "a coarse-selected repair with unknown schedule must retain the existing fail-closed fence"
    );
    let repair: (String, String, i64, String) = sqlx::query_as(
        "SELECT status,scheduled_at,attempt_count,payload_json FROM work_items WHERE id='repair'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        repair,
        ("pending".into(), "0-invalid".into(), 0, "{}".into())
    );
    let ordinary: (String, i64) =
        sqlx::query_as("SELECT status,attempt_count FROM work_items WHERE id='ordinary'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ordinary, ("pending".into(), 0));
}

#[tokio::test]
async fn due_time_metadata_keeps_scheduled_index_range_and_fifo_limit() {
    let pool = pool().await;
    for id in ["first", "second", "third"] {
        pending(
            &pool,
            id,
            WorkItemKind::InvokeAgent,
            "2026-12-11T13:41:56.500000000Z",
        )
        .await;
    }
    let items = select_pending_invoke_agents_for_start(&pool, now(), 2)
        .await
        .unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    let explain = format!("EXPLAIN (ANALYZE,COSTS OFF) {INVOKE_DUE_METADATA_SQL}");
    let plan = sqlx::query(sqlx::AssertSqlSafe(explain.as_str()))
        .bind(indexable_due_timestamp(now()))
        .bind(None::<&str>)
        .bind(0i64)
        .bind(DUE_METADATA_PAGE_SIZE)
        .fetch_all(&pool)
        .await
        .unwrap();
    let details = plan
        .iter()
        .map(|row| row.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        details.contains("execution_pending_invoke"),
        "{details}"
    );
    assert!(details.contains("scheduled_at") && details.contains("<="), "{details}");
    assert!(!details.contains("Seq Scan on work_items"), "{details}");
}
