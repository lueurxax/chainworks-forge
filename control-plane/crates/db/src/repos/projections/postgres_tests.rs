//! Set REVIEW_STORAGE_TEST_DATABASE_URL to an isolated PostgreSQL database.
//! The unbound fixture is a historical control. After binding, only the
//! PostgreSQL owner can answer, including while every local handle is held.
use super::*;
use crate::{session_store, writer};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

const IDEA: &str = "4fe4f926-04dd-4b9d-9e97-1929685f3010";
const RUN: &str = "4fe4f926-04dd-4b9d-9e97-1929685f3020";
const DONE: &str = "4fe4f926-04dd-4b9d-9e97-1929685f3021";
const MISSING: &str = "4fe4f926-04dd-4b9d-9e97-1929685f3099";

struct Fixture {
    _root: tempfile::TempDir,
    file: String,
    pool: PgPool,
    pg: PgPool,
    id: String,
    historical: serde_json::Value,
}

async fn open(file: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(file).await?;
    Ok(pool)
}

async fn views(pool: &PgPool) -> Result<serde_json::Value> {
    let all = list_all_projection(pool).await?;
    let active = list_active_projection(pool).await?;
    let idea = list_by_idea_projection(pool, IDEA).await?;
    let detail = find_run_projection(pool, RUN)
        .await?
        .context("missing active projection")?;
    assert_eq!(all.len(), 3);
    assert_eq!((&all[0].id[..], &all[1].id[..]), (RUN, DONE));
    assert!(!all[2].projection_present && all[2].projection_lag);
    assert_eq!(all[1].pending_approvals, 0);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].pending_approvals, 2);
    assert!(active[0].projection_lag);
    assert_eq!(active[0].workflow_title, "Projected");
    assert_eq!(detail.workflow_title, "Live");
    assert_eq!(idea.len(), 2);
    assert_eq!(
        detail.implementation_closeout_readiness_summary,
        Some(serde_json::json!({"state":"pending"}))
    );
    assert!(find_run_projection(pool, MISSING).await?.is_none());
    assert!(list_by_idea_projection(pool, MISSING).await?.is_empty());
    Ok(serde_json::to_value((all, active, idea, detail))?)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("runs.sqlite").display()
        );
        let pool = open(&file).await?;
        sqlx::raw_sql(
            r#"INSERT INTO ideas(id,title,body,created_at) VALUES
                ('4fe4f926-04dd-4b9d-9e97-1929685f3010','A','review','2026-12-10T00:00:00Z'),
                ('4fe4f926-04dd-4b9d-9e97-1929685f3011','B','other','2026-12-10T00:00:00Z');
            INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES
                ('4fe4f926-04dd-4b9d-9e97-1929685f3020','4fe4f926-04dd-4b9d-9e97-1929685f3010','running','wf','Live','a','out','2026-12-13T00:00:00Z'),
                ('4fe4f926-04dd-4b9d-9e97-1929685f3021','4fe4f926-04dd-4b9d-9e97-1929685f3010','completed','wf','Done','a','out','2026-12-12T00:00:00Z'),
                ('4fe4f926-04dd-4b9d-9e97-1929685f3022','4fe4f926-04dd-4b9d-9e97-1929685f3011','failed','wf','Other','b','out','2026-12-11T00:00:00Z');
            INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES
                ('4fe4f926-04dd-4b9d-9e97-1929685f3030','4fe4f926-04dd-4b9d-9e97-1929685f3020','review','pending','2026-12-13T00:01:00Z'),
                ('4fe4f926-04dd-4b9d-9e97-1929685f3031','4fe4f926-04dd-4b9d-9e97-1929685f3020','gate','requested','2026-12-13T00:02:00Z'),
                ('4fe4f926-04dd-4b9d-9e97-1929685f3032','4fe4f926-04dd-4b9d-9e97-1929685f3021','review','pending','2026-12-12T00:01:00Z');
            INSERT INTO run_summaries(run_id,idea_id,workflow_title,status,total_stages,completed_stages,failed_stages,
                pending_approvals,started_at,updated_at,implementation_completion_json,closeout_readiness_summary_json)
            SELECT id,idea_id,'Projected',status,4,2,1,CASE WHEN status='running' THEN 2 ELSE 0 END,
                 started_at,started_at,'{"complete":false}','{"state":"pending"}'
            FROM runs WHERE status!='failed';
            INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
            SELECT 'run_summaries','runs',id,'upsert',1 FROM runs WHERE status='running';"#,
        )
        .execute(&pool).await?;
        let historical = views(&pool).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let id = session_store::get(&pool)
            .context("unbound test store")?
            .id
            .clone();
        Ok(Self {
            _root: root,
            file,
            pool,
            pg,
            id,
            historical,
        })
    }

    async fn change(&self, sql: &'static str) -> Result<()> {
        let mut tx =
            writer::begin_repository_transaction(&self.pool, "projection.invalidation.upsert")
                .await?;
        sqlx::raw_sql(sql).execute(&mut **tx).await?;
        tx.commit().await
    }

    async fn check(&self, pending: i64, lag: bool) -> Result<()> {
        let row = find_run_projection(&self.pool, RUN)
            .await?
            .context("missing projection")?;
        assert_eq!((row.pending_approvals, row.projection_lag), (pending, lag));
        Ok(())
    }

    async fn close(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.pool).await {
            writer.shutdown().await;
        }
        self.pool.close().await;
    }

    async fn finish(&self) -> Result<()> {
        self.close().await;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn run_views_match_historical_control_with_all_local_connections_held() -> Result<()> {
    let f = Fixture::new().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let from_owner = tokio::time::timeout(Duration::from_secs(5), views(&f.pool)).await??;
    assert_eq!(from_owner, f.historical);
    drop(held);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn run_lag_tracks_each_invalidation_status_and_live_decision() -> Result<()> {
    let f = Fixture::new().await?;
    f.check(2, true).await?;
    f.change("INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
              SELECT 'run_summaries','runs',id,'upsert',2 FROM runs WHERE status='running';
              UPDATE projection_invalidation_log SET is_consumed=1 WHERE created_at_ms=1;").await?;
    f.check(2, true).await?;
    f.change("UPDATE projection_invalidation_log SET source_name='other' WHERE created_at_ms=2;
              INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
              SELECT 'stage_summaries','runs',id,'upsert',3 FROM runs WHERE status='running';").await?;
    f.check(2, false).await?;
    // Hold off the handoff worker while the new revision is committed but
    // has not yet reached the invalidation log.
    let initial = sqlx::query(
        "INSERT INTO public.run_progress(store_id,run_id,revision,run_status,published_at,applied_revision)
         VALUES($1,$2,1,'running','2026-12-13T00:00:00Z',1)"
    ).bind(&f.id).bind(RUN).execute(&f.pg).await?;
    assert_eq!(initial.rows_affected(), 1);
    let mut pause = f.pg.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&f.id)
        .execute(&mut *pause)
        .await?;
    sqlx::query(
        "UPDATE public.run_progress SET revision=revision+1 WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&f.id)
    .bind(RUN)
    .execute(&f.pg)
    .await?;
    f.check(2, true).await?;
    sqlx::query(
        "UPDATE public.run_progress SET applied_revision=revision WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&f.id)
    .bind(RUN)
    .execute(&f.pg)
    .await?;
    f.check(2, false).await?;
    pause.commit().await?;
    f.change("UPDATE approvals SET decision='granted',decided_at='2026-12-13T00:03:00Z' WHERE stage_id='gate';").await?;
    f.check(1, true).await?;
    f.change("UPDATE run_summaries SET pending_approvals=1 WHERE status='running';")
        .await?;
    f.check(1, false).await?;
    f.change("UPDATE run_summaries SET status='completed' WHERE status='running';")
        .await?;
    f.check(1, true).await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn run_views_stop_on_owner_loss_recover_after_restart_and_deny_quarantine() -> Result<()> {
    let mut f = Fixture::new().await?;
    crate::session_store::get(&f.pool).unwrap().pg.close().await;
    assert!(list_all_projection(&f.pool).await.is_err());
    assert!(list_active_projection(&f.pool).await.is_err());
    assert!(list_by_idea_projection(&f.pool, IDEA).await.is_err());
    assert!(find_run_projection(&f.pool, RUN).await.is_err());
    f.close().await;
    assert!(find_run_projection(&f.pool, RUN).await.is_err());
    f.pool = open(&f.file).await?;
    f.pg = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(&f.pool, f.pg.clone()).await?;
    // Cold admission repairs stale summaries and materialises missing ones.
    // The operator must see the same runs, with current canonical fields.
    let rebuilt = list_all_projection(&f.pool).await?;
    assert_eq!(rebuilt.len(), 3);
    for (row, old) in rebuilt.iter().zip(f.historical[0].as_array().unwrap()) {
        assert_eq!(row.id, old["id"]);
        assert_eq!(row.pending_approvals, old["pending_approvals"]);
        assert!(row.projection_present);
        let detail = find_run_projection(&f.pool, &row.id).await?.context("missing rebuilt run")?;
        if row.id == RUN {
            // The live listing keeps its projected title until its own
            // invalidation is consumed. Detail always reads canonical state.
            assert_eq!(detail.workflow_title, "Live");
            if row.projection_lag {
                assert_eq!(row.workflow_title, "Projected");
            } else {
                assert_eq!(row.workflow_title, detail.workflow_title);
            }
        } else {
            assert_eq!(row.workflow_title, detail.workflow_title);
        }
        assert_eq!(row.status, detail.status);
    }
    assert_eq!(list_active_projection(&f.pool).await?.len(), 1);
    assert_eq!(list_by_idea_projection(&f.pool, IDEA).await?.len(), 2);
    assert!(find_run_projection(&f.pool, MISSING).await?.is_none());
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'review_source_quarantine',$2,jsonb_build_object('run_id',$2::text))",
    )
    .bind(&f.id)
    .bind(RUN)
    .execute(&f.pg)
    .await?;
    assert!(list_all_projection(&f.pool).await.is_err());
    assert!(find_run_projection(&f.pool, RUN).await.is_err());
    assert!(list_by_idea_projection(&f.pool, MISSING).await.is_err());
    f.finish().await
}
