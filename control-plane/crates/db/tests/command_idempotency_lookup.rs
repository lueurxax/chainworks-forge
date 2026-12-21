//! Compare the actual intent lookup on both populations. The PostgreSQL
//! plan includes misses, filtered tuples, and the latest failed generation.
use db::repos::command_idempotency;
use sqlx::PgPool;

mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
async fn pool() -> PgPool {
    pg_fixture::registered("").await.unwrap()
}

async fn lease(
    pool: &PgPool,
    principal: &str,
    request: &str,
    command: &str,
    intent: &str,
    generation: i64,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO command_idempotency
        (principal_id,request_id,command,intent_hash,lease_generation,lease_state,
         acquired_at,expires_at,committed_at,outcome_json,failure_code)
        VALUES($1,$2,$3,$4,$5,$6,'2026-12-11T00:00:00Z','2026-12-12T00:00:00Z',
          CASE WHEN $6='committed' THEN '2026-12-11T00:01:00Z' END,
          CASE WHEN $6='committed' THEN '{\"result\":\"canonical\"}' END,
          CASE WHEN $6='failed' THEN 'retained_failure' END)",
    )
    .bind(principal)
    .bind(request)
    .bind(command)
    .bind(intent)
    .bind(generation)
    .bind(state)
    .execute(pool)
    .await?;
    Ok(())
}

async fn lookup_steps(
    pool: &PgPool,
    intent: &str,
) -> (Option<command_idempotency::CommandIdempotencyLease>, usize) {
    let found = command_idempotency::find_committed_by_intent(pool,"p","stages.retry",intent).await.unwrap();
    let (owner,digest,position):(String,String,i64)=sqlx::query_as(
        "SELECT s.store_id,s.import_sha256,f.applied_seq FROM public.session_stores s
         JOIN public.execution_frontiers f USING(store_id) WHERE s.store_id=current_setting('chainworks.store_id')")
         .fetch_one(pool).await.unwrap();
    let plan:sqlx::types::Json<serde_json::Value>=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE,FORMAT JSON) ",
        include_str!("../src/repos/command_journal/leases.sql"))).bind(owner).bind(digest).bind(position)
        .bind("p").bind(Option::<&str>::None).bind("stages.retry").bind(intent)
        .fetch_one(pool).await.unwrap();
    (found,pg_fixture::plan_visits(&plan[0]["Plan"]))
}

fn assert_canonical(found: Option<command_idempotency::CommandIdempotencyLease>) {
    let found = found.expect("canonical committed intent");
    assert_eq!(found.request_id, "zz-target");
    assert_eq!(found.lease_generation, 7);
    assert_eq!(
        found.outcome_json.as_deref(),
        Some("{\"result\":\"canonical\"}")
    );
}

async fn add_history(pool: &PgPool) {
    sqlx::query("WITH RECURSIVE history(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM history WHERE n<999)
        INSERT INTO command_idempotency
        (principal_id,request_id,command,intent_hash,lease_generation,lease_state,acquired_at,expires_at)
        SELECT 'p','history-'||lpad(n::text,4,'0'),'stages.retry',
          CASE WHEN n%4 IN (0,1) THEN 'wanted' ELSE 'unrelated-'||lpad(n::text,4,'0') END,
          1,CASE n%4 WHEN 0 THEN 'abandoned' WHEN 1 THEN 'failed' WHEN 2 THEN 'pending' ELSE 'committed' END,
          '2026-12-11T00:00:00Z','2026-12-12T00:00:00Z' FROM history")
        .execute(pool).await.unwrap();
}

#[tokio::test]
async fn committed_intent_lookup_does_not_scan_unrelated_and_retired_history() {
    let pool = pool().await;
    lease(
        &pool,
        "p",
        "zz-target",
        "stages.retry",
        "wanted",
        1,
        "abandoned",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "zz-target",
        "stages.retry",
        "wanted",
        7,
        "committed",
    )
    .await
    .unwrap();
    // Warm the actual repository statement before counting its work.
    command_idempotency::find_committed_by_intent(&pool, "p", "stages.retry", "wanted")
        .await
        .unwrap();
    let (found, small) = lookup_steps(&pool, "wanted").await;
    assert_canonical(found);
    add_history(&pool).await;
    let (found, large) = lookup_steps(&pool, "wanted").await;
    assert_canonical(found);
    println!("committed intent hit PostgreSQL rows visited: small={small}, large={large}");
    assert!(large<=small+64,
        "committed intent lookup must seek the scoped active index, not walk 1000 unrelated/retired leases: small={small}, large={large}");
}

#[tokio::test]
async fn committed_intent_lookup_miss_does_not_scan_history() {
    let pool = pool().await;
    command_idempotency::find_committed_by_intent(&pool, "p", "stages.retry", "fresh-intent")
        .await
        .unwrap();
    let (found, small) = lookup_steps(&pool, "fresh-intent").await;
    assert!(found.is_none());
    add_history(&pool).await;
    let (found, large) = lookup_steps(&pool, "fresh-intent").await;
    assert!(
        found.is_none(),
        "fresh retry intent must not alias an unrelated or retired lease"
    );
    println!("committed intent miss PostgreSQL rows visited: small={small}, large={large}");
    assert!(large <= small + 64,
        "fresh intent miss must seek its scoped active index rather than walk history: small={small}, large={large}");
}

#[tokio::test]
async fn committed_intent_lookup_preserves_scope_state_generation_and_conflicts() {
    let pool = pool().await;
    lease(
        &pool,
        "p",
        "zz-target",
        "stages.retry",
        "wanted",
        1,
        "abandoned",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "zz-target",
        "stages.retry",
        "wanted",
        7,
        "committed",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "old-failed",
        "stages.retry",
        "wanted",
        1,
        "failed",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "pending",
        "stages.retry",
        "pending-only",
        1,
        "pending",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "failed",
        "stages.retry",
        "failed-only",
        1,
        "failed",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "retired",
        "stages.retry",
        "retired-only",
        1,
        "abandoned",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "other",
        "other-target",
        "stages.retry",
        "wanted",
        1,
        "committed",
    )
    .await
    .unwrap();
    lease(
        &pool,
        "p",
        "other-command",
        "runs.cancel",
        "wanted",
        1,
        "committed",
    )
    .await
    .unwrap();
    let found = command_idempotency::find_committed_by_intent(&pool, "p", "stages.retry", "wanted")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            found.request_id.as_str(),
            found.lease_generation,
            found.lease_state.as_str()
        ),
        ("zz-target", 7, "committed")
    );
    for (principal, command, intent) in [
        ("missing", "stages.retry", "wanted"),
        ("p", "missing", "wanted"),
        ("p", "stages.retry", "missing"),
        ("p", "stages.retry", "pending-only"),
        ("p", "stages.retry", "failed-only"),
        ("p", "stages.retry", "retired-only"),
    ] {
        assert!(
            command_idempotency::find_committed_by_intent(&pool, principal, command, intent)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        command_idempotency::find_committed_by_intent(&pool, "other", "stages.retry", "wanted")
            .await
            .unwrap()
            .unwrap()
            .request_id,
        "other-target"
    );
    assert_eq!(
        command_idempotency::find_committed_by_intent(&pool, "p", "runs.cancel", "wanted")
            .await
            .unwrap()
            .unwrap()
            .request_id,
        "other-command"
    );
    assert!(lease(
        &pool,
        "p",
        "new-conflict",
        "stages.retry",
        "wanted",
        1,
        "pending"
    )
    .await
    .unwrap_err()
    .as_database_error()
    .unwrap()
    .is_unique_violation());
    assert!(lease(
        &pool,
        "p",
        "zz-target",
        "stages.retry",
        "different",
        8,
        "pending"
    )
    .await
    .unwrap_err()
    .as_database_error()
    .unwrap()
    .is_unique_violation());
    let replay =
        command_idempotency::find_committed_by_intent(&pool, "p", "stages.retry", "wanted")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        (replay.request_id, replay.lease_generation),
        ("zz-target".into(), 7)
    );
}
