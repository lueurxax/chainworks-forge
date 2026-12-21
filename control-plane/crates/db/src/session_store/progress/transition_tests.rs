use super::*;
use futures_util::FutureExt;
use sqlx::{Acquire, PgPool, Postgres, Transaction};

fn store(pg: PgPool) -> Store {
    Store {
        writer: Default::default(),
        pg,
        id: uuid::Uuid::new_v4().to_string(),
        digest: "a".repeat(64),
        review_identity: uuid::Uuid::new_v4().to_string(),
        body_root: Default::default(),
        object_root: None,
        progress: Default::default(),
        scheduler: Arc::new(tokio::sync::RwLock::with_max_readers((), 2)),
        operator_commit: Default::default(),
        authority: Default::default(),
        failed: Default::default(),
        stripes: Vec::new(),
    }
}

fn offline() -> Store {
    store(
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new()),
    )
}

#[tokio::test]
async fn transition_fences_same_run_publication_and_flush_but_not_other_runs() -> Result<()> {
    let store = offline();
    let run = RunId::new();
    let permit_one = transition_permit(&store, run).await?;
    assert!(source_permit(&store, run).now_or_never().is_none());
    assert!(store.progress.admission.try_write().is_err());
    let other = transition_permit(&store, RunId::new())
        .now_or_never()
        .context("unrelated run stalled")??;
    drop(other);
    drop(permit_one);
    assert!(store.progress.admission.try_write().is_ok());
    assert!(store.progress.publication_lock(run).try_lock().is_ok());
    Ok(())
}

#[tokio::test]
async fn progress_pressure_defers_transition_without_offering_a_revision() -> Result<()> {
    let store = offline();
    let run = RunId::new();
    let runtime = &store.progress;
    runtime.pressured.store(true, Ordering::Release);
    assert!(matches!(transition_permit(&store, run).await,
        Err(e) if e.is::<ProgressPublicationPending>()));
    runtime.pressured.store(false, Ordering::Release);
    runtime.invalidations.store(
        projection_invalidation::MAX_INVALIDATION_ROWS - BATCH,
        Ordering::Release,
    );
    assert!(matches!(transition_permit(&store, run).await,
        Err(e) if e.is::<ProgressPublicationPending>()));
    assert!(runtime.wake.notified().now_or_never().is_none());
    assert!(!runtime.observed.lock().unwrap().contains(&run));
    runtime.invalidations.store(0, Ordering::Release);
    let _admitted = transition_permit(&store, run).await?;
    Ok(())
}

async fn seeded() -> Result<(Store, RunId, Transaction<'static, Postgres>)> {
    let pg = crate::pg_fixture::server().await?;
    crate::review_storage::verify_backend(&pg).await?;
    let store = store(pg);
    let run = RunId::new();
    let mut tx = store.pg.begin().await?;
    sqlx::query("INSERT INTO public.session_stores(store_id,import_sha256) VALUES($1,$2)")
        .bind(&store.id)
        .bind(&store.digest)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO public.execution_frontiers(store_id,applied_seq,token)
                 VALUES($1,0,REPEAT('0',32))",
    )
    .bind(&store.id)
    .execute(&mut *tx)
    .await?;
    let facts = serde_json::json!({
        "id": run.to_string(), "idea_id": uuid::Uuid::new_v4().to_string(),
        "status":"running", "current_state":"review", "completed_at": null,
        "context_valid":1, "context_version":null, "cancellation_requested_at":null,
        "workflow_snapshot_hash":"b".repeat(64),"catalog_snapshot_hash":"c".repeat(64)
    });
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
        VALUES($1,'runs',$2,$3::jsonb),($1,'control_runs',$2,$3::jsonb)",
    )
    .bind(&store.id)
    .bind(run.to_string())
    .bind(facts.to_string())
    .execute(&mut *tx)
    .await?;
    store.lock_pg(&mut tx).await?;
    Ok((store, run, tx))
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn transition_progress_rolls_back_and_only_the_committed_revision_wakes_delivery(
) -> Result<()> {
    let (store, run, mut tx) = seeded().await?;
    let _guard = transition_permit(&store, run).await?;
    *store.progress.joining.lock().unwrap() = Some(Batch {
        capacity: 1,
        ordinary: BTreeMap::new(),
    });
    let mut abandoned = tx.begin().await?;
    assert_eq!(
        record_transition(&mut abandoned, &store, run, "review").await?,
        1
    );
    abandoned.rollback().await?;
    let revision = record_transition(&mut tx, &store, run, "review").await?;
    assert_eq!(revision, 1);
    assert!(store.progress.wake.notified().now_or_never().is_none());
    assert!(store
        .progress
        .joining
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .ordinary
        .is_empty());
    assert!(!store.progress.observed.lock().unwrap().contains(&run));
    tx.commit().await?;
    transition_committed(&store, run, revision);
    assert!(store.progress.wake.notified().now_or_never().is_some());
    assert_eq!(
        store
            .progress
            .joining
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .ordinary,
        BTreeMap::from([(run.to_string(), 1)])
    );
    assert!(store.progress.observed.lock().unwrap().contains(&run));
    let row: (i64, i64, String, String) = sqlx::query_as(
        "SELECT revision,applied_revision,run_status,current_state
         FROM public.run_progress WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&store.id)
    .bind(run.to_string())
    .fetch_one(&store.pg)
    .await?;
    sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
        .bind(&store.id)
        .execute(&store.pg)
        .await?;
    sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
        .bind(&store.id)
        .execute(&store.pg)
        .await?;
    assert_eq!(row, (1, 0, "running".into(), "review".into()));
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn transition_rejects_stale_or_quarantined_state_and_preserves_pending_checkpoint(
) -> Result<()> {
    let (store, run, mut tx) = seeded().await?;
    let _guard = transition_permit(&store, run).await?;
    for (state, patch) in [
        ("other", serde_json::json!({})),
        ("review", serde_json::json!({"status":"waiting_approval"})),
        (
            "review",
            serde_json::json!({"cancellation_requested_at":Utc::now().to_rfc3339()}),
        ),
        (
            "review",
            serde_json::json!({"completed_at":Utc::now().to_rfc3339()}),
        ),
    ] {
        let mut changed = tx.begin().await?;
        sqlx::query(
            "UPDATE public.publication_guards SET facts=facts || $2::jsonb WHERE store_id=$1",
        )
        .bind(&store.id)
        .bind(patch.to_string())
        .execute(&mut *changed)
        .await?;
        let err = record_transition(&mut changed, &store, run, state)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "progress_source_unavailable");
        changed.rollback().await?;
    }
    let mut quarantined = tx.begin().await?;
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'review_source_quarantine',$2,jsonb_build_object('run_id',$2::text))",
    )
    .bind(&store.id)
    .bind(run.to_string())
    .execute(&mut *quarantined)
    .await?;
    let err = record_transition(&mut quarantined, &store, run, "review")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "progress_source_unavailable");
    quarantined.rollback().await?;
    let stamp = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO public.run_progress(store_id,run_id,revision,run_status,current_state,published_at)
                 VALUES($1,$2,3,'waiting_approval','grant',$3)")
        .bind(&store.id).bind(run.to_string()).bind(&stamp).execute(&mut *tx).await?;
    let err = record_transition(&mut tx, &store, run, "review")
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "progress_checkpoint_source_changed");
    let row: (i64, i64, String, String, String) = sqlx::query_as(
        "SELECT revision,applied_revision,run_status,current_state,published_at
         FROM public.run_progress WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&store.id)
    .bind(run.to_string())
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        row,
        (3, 0, "waiting_approval".into(), "grant".into(), stamp)
    );
    Ok(())
}
