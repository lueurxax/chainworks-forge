use super::*;
use crate::{repos::approvals, session_store, writer};
use domain::ids::IdeaId;
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

struct Fixture {
    _root: tempfile::TempDir,
    url: String,
    db: PgPool,
    pg: PgPool,
    store: Arc<Store>,
    run: RunId,
}

fn id(n: u128) -> String {
    uuid::Uuid::from_u128(n).to_string()
}

async fn connect(url: &str) -> Result<PgPool> {
    let db = crate::pg_fixture::registered(url).await?;
    Ok(db)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let url = format!(
            "{}",
            root.path().join("control.sqlite").display()
        );
        let db = connect(&url).await?;
        let idea = IdeaId::new();
        let run = RunId::new();
        let mut tx = db.begin().await?;
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at)
                     VALUES($1,'review','task','2026-12-15T00:00:00Z')",
        )
        .bind(idea.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                     workspace_root,artifact_root,started_at,current_state,closeout_readiness_mode)
                     VALUES($1,$2,'running','wf','wf','root','objects',
                            '2026-12-15T00:00:00Z','review','enforcement')",
        )
        .bind(run.to_string())
        .bind(idea.to_string())
        .execute(&mut *tx)
        .await?;

        for (stage, state, time) in [
            (12, "review", "2026-12-15T01:00:00Z"),
            (11, "review", "2026-12-15T00:58:00Z"),
            (14, "waiting", "2026-12-15T01:01:00Z"),
            (13, "waiting", "2026-12-15T01:02:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO stage_executions(id,run_id,stage_id,label,status,
                         stage_type,started_at,completed_at) VALUES($1,$2,$3,$3,'completed',
                         'manual_gate',$4,'2026-12-15T01:08:00Z')",
            )
            .bind(id(stage))
            .bind(run.to_string())
            .bind(state)
            .bind(time)
            .execute(&mut *tx)
            .await?;
        }
        for (approval, state, attempt, decision, time) in [
            (24, "review", Some(11), "rejected", "2026-12-15T01:05:00Z"),
            (23, "review", Some(11), "granted", "2026-12-15T01:04:00Z"),
            (22, "review", Some(12), "expired", "2026-12-15T01:06:00Z"),
            (21, "review", None, "pending", "2026-12-15T01:07:00Z"),
            (26, "waiting", Some(14), "granted", "2026-12-15T01:04:00Z"),
            (25, "waiting", None, "rejected", "2026-12-15T01:06:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at)
                         VALUES($1,$2,$3,$4,$5,CASE WHEN $4<>'pending' THEN $5 END)",
            )
            .bind(id(approval))
            .bind(run.to_string())
            .bind(state)
            .bind(decision)
            .bind(time)
            .execute(&mut *tx)
            .await?;
            if let Some(stage) = attempt {
                sqlx::query(
                    "INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id)
                             VALUES($1,$2)",
                )
                .bind(id(approval))
                .bind(id(stage))
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        assert_eq!(read(&db, run, "review", true).await?, Some((0, Some("granted".into()))));
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let store = get(&db).context("bound owner")?;
        Ok(Self {
            _root: root,
            url,
            db,
            pg,
            store,
            run,
        })
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }

    async fn finish(self) -> Result<()> {
        self.stop().await;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.store.id)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.store.id)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn latest_linked_decision_uses_both_insertion_orders_without_local_connections() -> Result<()>
{
    let f = Fixture::new().await?;
    let mut conn = f.db.acquire().await?;
    let expected = approvals::decision_for_attempt(&mut conn, f.run, "review", None, false).await?;
    assert_eq!(expected.as_deref(), Some("granted"));
    let mut held = vec![conn];
    for _ in 1..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let inputs =
        tokio::time::timeout(Duration::from_secs(3), read(&f.db, f.run, "review", true)).await??;
    assert_eq!(inputs, Some((0, expected)));
    let lookup = |n, legacy| approvals::decision_for_stage(
        &f.db, f.run, "review", Some(id(n).parse().unwrap()), legacy,
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        assert_eq!(lookup(12,false).await?.as_deref(),Some("expired"));
        assert_eq!(lookup(11,false).await?.as_deref(),Some("granted"));
        assert_eq!(lookup(13,false).await?,None);
        // A newer, unlinked request overlaps both lifetimes. Neither can
        // claim it, even when reading an old file-based workflow.
        assert_eq!(lookup(12,true).await?.as_deref(),Some("expired"));
        assert_eq!(lookup(11,true).await?.as_deref(),Some("granted"));
        anyhow::Ok(())
    }).await.context("approval lookup used local projection")??;
    assert_eq!(read(&f.db, f.run, "review", false).await?, Some((0, None)));
    drop(held);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn older_attempt_and_unlinked_requests_never_supply_a_missing_decision() -> Result<()> {
    let f = Fixture::new().await?;
    for state in ["waiting", "absent"] {
        let mut conn = f.db.acquire().await?;
        assert_eq!(
            approvals::decision_for_attempt(&mut conn, f.run, state, None, false).await?,
            None
        );
        assert_eq!(read(&f.db, f.run, state, true).await?, Some((0, None)));
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn commit_checks_head_and_decision_including_pinned_absence_in_its_own_transaction(
) -> Result<()> {
    let f = Fixture::new().await?;
    let mut tx = f.pg.begin().await?;
    let grant = Some(Some("granted"));
    check(&mut tx, &f.store, f.run, "review", 0, grant).await?;
    check(&mut tx, &f.store, f.run, "waiting", 0, Some(None)).await?;
    assert!(check(&mut tx, &f.store, f.run, "review", 0, Some(None))
        .await
        .is_err());
    let changed = sqlx::query(
        "UPDATE public.publication_guards
        SET facts=jsonb_set(facts,'{decision}',to_jsonb('rejected'::text))
        WHERE store_id=$1 AND relation IN ('approvals','control_approvals') AND identity=$2",
    )
    .bind(&f.store.id)
    .bind(id(23))
    .execute(&mut *tx)
    .await?;
    assert_eq!(changed.rows_affected(), 2);
    assert!(check(&mut tx, &f.store, f.run, "review", 0, grant)
        .await
        .is_err());
    check(&mut tx, &f.store, f.run, "review", 0, None).await?;
    sqlx::query(
        "INSERT INTO public.workflow_output_generations(store_id,run_id,generation,
            stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
            VALUES($1,$2,1,$3,0,'[]','first',repeat('a',64),'2026-12-15T01:09:00Z')",
    )
    .bind(&f.store.id)
    .bind(f.run.to_string())
    .bind(id(11))
    .execute(&mut *tx)
    .await?;
    assert!(check(&mut tx, &f.store, f.run, "review", 0, None)
        .await
        .is_err());
    check(
        &mut tx,
        &f.store,
        f.run,
        "review",
        1,
        Some(Some("rejected")),
    )
    .await?;
    tx.rollback().await?;
    assert_eq!(
        read(&f.db, f.run, "review", true).await?,
        Some((0, Some("granted".into())))
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn incomplete_or_ambiguous_attempt_images_cannot_select_an_older_request() -> Result<()> {
    let f = Fixture::new().await?;
    for (relation, key, field) in [
        ("stage_executions", 11, "rowid"),
        ("control_stage_executions", 11, "stage_id"),
        ("approvals", 23, "rowid"),
        ("control_approvals", 23, "decision"),
        ("workflow_gate_approval_attempts", 23, "approval_id"),
    ] {
        let mut tx = f.pg.begin().await?;
        let changed = sqlx::query(
            "UPDATE public.publication_guards SET facts=facts-$4::text
                  WHERE store_id=$1 AND relation=$2 AND identity=$3",
        )
        .bind(&f.store.id)
        .bind(relation)
        .bind(id(key))
        .bind(field)
        .execute(&mut *tx)
        .await?;
        assert_eq!(changed.rows_affected(), 1);
        assert!(
            snapshot(&mut *tx, &f.store, f.run, "review", true, None, false)
                .await
                .is_err(),
            "{relation}.{field}"
        );
        tx.rollback().await?;
    }
    let mut tx = f.pg.begin().await?;
    sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{rowid}','1'::jsonb)
                 WHERE store_id=$1 AND relation='approvals' AND facts->>'stage_id'='review'",
    )
    .bind(&f.store.id)
    .execute(&mut *tx)
    .await?;
    assert!(snapshot(&mut *tx, &f.store, f.run, "review", true, None, false)
        .await
        .is_err());
    tx.rollback().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn quarantine_stale_frontier_and_wrong_snapshot_block_even_head_only_reads() -> Result<()> {
    let f = Fixture::new().await?;
    for statement in [
        "UPDATE public.execution_frontiers SET applied_seq=applied_seq+1 WHERE store_id=$1",
        "UPDATE public.session_stores SET import_sha256=repeat('0',64) WHERE store_id=$1",
        "UPDATE public.publication_guards SET facts=facts-'workflow_snapshot_hash'
         WHERE store_id=$1 AND relation='control_run_snapshots'",
        "UPDATE public.publication_guards SET facts=facts-'workflow_snapshot_json'
         WHERE store_id=$1 AND relation='control_run_snapshots'",
        "UPDATE public.publication_guards SET facts=facts-'catalog_snapshot_hash'
         WHERE store_id=$1 AND relation='runs'",
        "UPDATE public.publication_guards SET facts=facts-'context_version'
         WHERE store_id=$1 AND relation='runs'",
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
         VALUES($1,'review_source_quarantine','blocked','{}'::jsonb)",
    ] {
        let mut tx = f.pg.begin().await?;
        let changed = sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(&f.store.id)
            .execute(&mut *tx)
            .await?;
        assert_eq!(changed.rows_affected(), 1);
        assert!(
            snapshot(&mut *tx, &f.store, f.run, "review", false, None, false)
                .await
                .is_err(),
            "{statement}"
        );
        tx.rollback().await?;
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn control_rollback_and_owner_loss_never_allow_a_local_decision() -> Result<()> {
    let mut f = Fixture::new().await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "command.ResolveApproval").await?;
    sqlx::query("UPDATE approvals SET decision='rejected' WHERE id=$1")
        .bind(id(23))
        .execute(&mut **tx)
        .await?;
    {
        let pin = read(&f.db, f.run, "review", true);
        tokio::pin!(pin);
        assert!(tokio::time::timeout(Duration::from_millis(80), &mut pin)
            .await
            .is_err());
        tx.rollback().await?;
        assert_eq!(pin.await?, Some((0, Some("granted".into()))));
    }
    crate::session_store::get(&f.db).unwrap().pg.close().await;
    assert!(read(&f.db, f.run, "review", true).await.is_err());
    f.stop().await;
    assert!(read(&f.db, f.run, "review", true).await.is_err());
    f.db = connect(&f.url).await?;
    f.pg = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    assert_eq!(
        read(&f.db, f.run, "review", true).await?,
        Some((0, Some("granted".into())))
    );
    f.finish().await
}
