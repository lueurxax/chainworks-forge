use super::*;
use crate::{session_store, writer};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

const RUN: &str = "36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02";
const MISSING: &str = "36e9f9b5-c6bd-4e8a-a5ed-7773b205fb04";

struct Fixture {
    _root: tempfile::TempDir,
    file: String,
    pool: PgPool,
    pg: PgPool,
    id: String,
    control: serde_json::Value,
}

async fn open(file: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(file).await?;
    Ok(pool)
}

async fn views(pool: &PgPool) -> Result<serde_json::Value> {
    let stages = list_stages_projection(pool, RUN).await?;
    assert_eq!(stages.len(), 2);
    assert_eq!(stages[0].stage_id, "review");
    assert!(stages[0].projection_present && !stages[0].projection_lag);
    assert!(stages[0].has_artifacts && stages[0].has_validation_failure);
    assert!(stages[0].has_pending_approval && stages[0].is_retry_authoritative);
    assert_eq!(stages[0].retry_authority_state.as_deref(), Some("active"));
    assert!(!stages[1].projection_present && stages[1].projection_lag);
    assert!(list_stages_projection(pool, MISSING).await?.is_empty());
    let inbox = list_pending_inbox_projection(pool).await?;
    assert_eq!(inbox.len(), 2);
    assert_eq!(
        inbox[0].comment.as_deref(),
        Some("Verify original generation")
    );
    assert_eq!(inbox[1].stage_id, "publish");
    Ok(serde_json::to_value((stages, inbox))?)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("operator.sqlite").display()
        );
        let pool = open(&file).await?;
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        // A direct execution handle only admits a PostgreSQL route. Pin
        // it before inserting the historical stage and approval records.
        crate::pg_fixture::require_postgres(&pool).await?;
        sqlx::raw_sql(
            r#"INSERT INTO ideas(id,title,body,created_at) VALUES
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb01','Test','body','2026-12-10T00:00:00Z');
            INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb01','running','wf','Review','a','out','2026-12-13T00:00:00Z'),
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb03','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb01','completed','wf','Done','b','out','2026-12-12T00:00:00Z');
            INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,settlement_kind,started_at,completed_at,terminal_reason) VALUES
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb11','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02','review','Review retry','failed',2,3,'failed','2026-12-13T00:01:00Z','2026-12-13T00:02:00Z','failure'),
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb12','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02','publish','Publish','running',1,1,NULL,'2026-12-13T00:03:00Z',NULL,NULL);
            INSERT INTO stage_summaries(stage_execution_id,run_id,stage_id,label,status,attempt_number,
                      has_artifacts,has_pending_approval,has_validation_failure,retry_authority_id,is_retry_authoritative,retry_authority_state,updated_at)
                SELECT id,run_id,stage_id,label,status,attempt_number,1,1,1,'36e9f9b5-c6bd-4e8a-a5ed-7773b205fb31',1,'active','2026-12-13T00:04:00Z'
                FROM stage_executions WHERE stage_id='review';
            INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,comment,expires_at) VALUES
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb22','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02','publish','requested','2026-12-13T00:04:00Z',NULL,NULL),
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb21','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02','review','pending','2026-12-13T00:03:00Z','Verify original generation','2026-12-15T00:04:00Z'),
                ('36e9f9b5-c6bd-4e8a-a5ed-7773b205fb23','36e9f9b5-c6bd-4e8a-a5ed-7773b205fb03','closed','pending','2026-12-12T00:01:00Z',NULL,NULL);
            INSERT INTO approval_inbox(approval_id,run_id,stage_id,workflow_title,requested_at,expires_at,updated_at)
                SELECT id,run_id,stage_id,'Projection title',requested_at,expires_at,requested_at FROM approvals;
            INSERT INTO run_summaries(run_id,idea_id,workflow_id,workflow_title,status,workspace_root,artifact_root,
                started_at,pending_approvals,updated_at)
                SELECT id,idea_id,workflow_id,workflow_title,status,workspace_root,artifact_root,started_at,2,started_at
                FROM runs WHERE status='running';"#,
        ).execute(&pool).await?;
        // These are pre-existing, deliberately partial projections. Pin
        // their exact checkpoint so a restart can distinguish them from
        // uncheckpointed runs that require a full startup reconstruction.
        let positions = sqlx::query("INSERT INTO public.run_progress
             (store_id,run_id,revision,run_status,current_state,completed_at,published_at,applied_revision)
             SELECT current_setting('chainworks.store_id'),id,1,status,current_state,completed_at,started_at,1
             FROM runs").execute(&pool).await?;
        assert_eq!(positions.rows_affected(), 2);
        let control = views(&pool).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let id = session_store::get(&pool)
            .context("missing operator owner")?
            .id
            .clone();
        Ok(Self {
            _root: root,
            file,
            pool,
            pg,
            id,
            control,
        })
    }

    async fn change(&self, sql: &'static str) -> Result<()> {
        let mut tx =
            writer::begin_repository_transaction(&self.pool, "projection.invalidation.upsert")
                .await?;
        sqlx::raw_sql(sql).execute(&mut **tx).await?;
        tx.commit().await
    }

    async fn check_lag(&self, stage: bool, run: bool) -> Result<()> {
        assert_eq!(
            list_stages_projection(&self.pool, RUN).await?[0].projection_lag,
            stage
        );
        assert_eq!(
            find_run_projection(&self.pool, RUN)
                .await?
                .context("missing run")?
                .projection_lag,
            run
        );
        Ok(())
    }

    async fn unavailable(&self) {
        assert!(list_stages_projection(&self.pool, RUN).await.is_err());
        assert!(list_pending_inbox_projection(&self.pool).await.is_err());
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.pool).await {
            writer.shutdown().await;
        }
        self.pool.close().await;
    }

    async fn finish(&self) -> Result<()> {
        self.stop().await;
        let mut tx = self.pg.begin().await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn stage_and_inbox_match_every_field_with_all_local_connections_held() -> Result<()> {
    let f = Fixture::new().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let from_owner = tokio::time::timeout(Duration::from_secs(5), views(&f.pool)).await??;
    assert_eq!(from_owner, f.control);
    let run = RUN.parse::<RunId>()?;
    let owner = session_store::get(&f.pool).context("missing owner")?;
    let expected = crate::review_storage::recovery::cold::Owner::new(&f.id, &owner.digest)?;
    let direct = session_store::Execution::open(f.pg.clone(), &expected, f._root.path()).await?;
    assert_eq!(serde_json::to_value((direct.stage_summaries(run).await?, direct.pending_inbox().await?))?, f.control);
    assert_eq!(direct.approvals(run).await?.len(),2);
    assert_eq!(direct.run_projection(run).await?.unwrap().id, RUN);
    tokio::time::timeout(Duration::from_secs(2), async {
        use crate::repos::approvals;
        let all = approvals::list_by_run(&f.pool, run).await?;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].stage_id,"review");
        let pending = approvals::list_pending(&f.pool).await?;
        assert_eq!(serde_json::to_value(&all)?,serde_json::to_value(&pending)?);
        let latest = approvals::find_pending_by_run_stage(&f.pool, run, "review").await?.unwrap();
        assert_eq!(latest.id,all[0].id);
        assert_eq!(approvals::find_by_id(&f.pool,latest.id).await?.unwrap().comment,all[0].comment);
        Ok::<_,anyhow::Error>(())
    }).await??;
    drop(held);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn checkpoint_does_not_replace_unchanged_stage_and_inbox_records() -> Result<()> {
    let f = Fixture::new().await?;
    let run = RUN.parse::<RunId>()?;
    rebuild_stage_summaries(&f.pool, run).await?;
    rebuild_approval_inbox(&f.pool, run).await?;
    // PostgreSQL may change a tuple's physical location on UPDATE.
    // Detect actual removal of an existing record, even if its key is reused.
    let probe = crate::pg_fixture::WriteProbe::install(
        &f.pool, "publication_guards", "DELETE",
        "OLD.relation IN ('control_stage_summaries','control_approval_inbox')",
        "INSERT INTO @log@(entry) VALUES(OLD.identity)",
    ).await?;
    async fn rows(pool: &PgPool) -> Result<Vec<(String,String,String)>> {
        Ok(sqlx::query_as(
            "SELECT stage_execution_id,stage_id,updated_at FROM stage_summaries WHERE run_id=$1
             UNION ALL SELECT approval_id,stage_id,updated_at FROM approval_inbox WHERE run_id=$1 ORDER BY 1"
        ).bind(RUN).fetch_all(pool).await?)
    }
    let before = rows(&f.pool).await?;
    assert_eq!(before.len(),4);
    rebuild_stage_summaries(&f.pool, run).await?;
    rebuild_approval_inbox(&f.pool, run).await?;
    let after = rows(&f.pool).await?;
    assert_eq!(after.len(),before.len());
    for (a,b) in before.iter().zip(after.iter()) {
        assert_eq!((&a.0,&a.1), (&b.0,&b.1));
        assert!(b.2>=a.2);
    }
    assert!(probe.entries().await?.is_empty());
    probe.remove().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn stage_and_run_lag_are_independent_and_rebuilds_replace_prior_membership() -> Result<()> {
    let f = Fixture::new().await?;
    f.check_lag(false, false).await?;
    f.change("INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
              SELECT 'stage_summaries','stages',id,'upsert',1 FROM runs WHERE status='running';").await?;
    f.check_lag(true, false).await?;
    f.change("INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
              SELECT 'stage_summaries','stages',id,'upsert',2 FROM runs WHERE status='running';
              UPDATE projection_invalidation_log SET is_consumed=1 WHERE created_at_ms=1;").await?;
    f.check_lag(true, false).await?;
    f.change("UPDATE projection_invalidation_log SET source_name='other' WHERE created_at_ms=2;
              INSERT INTO projection_invalidation_log(projection_name,source_name,primary_key,invalidation_kind,created_at_ms)
              SELECT 'run_summaries','runs',id,'upsert',3 FROM runs WHERE status='running';").await?;
    f.check_lag(false, true).await?;
    f.change("UPDATE stage_summaries SET attempt_number=1;")
        .await?;
    f.check_lag(true, true).await?;
    let run = RUN.parse::<RunId>()?;
    f.change("UPDATE approvals SET decision='granted', decided_at='2026-12-13T00:15:00Z' WHERE stage_id='review';").await?;
    rebuild_approval_inbox(&f.pool, run).await?;
    rebuild_stage_summaries(&f.pool, run).await?;
    f.check_lag(false, true).await?;
    let inbox = list_pending_inbox_projection(&f.pool).await?;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].stage_id, "publish");
    let stages = list_stages_projection(&f.pool, RUN).await?;
    assert!(stages
        .iter()
        .all(|s| s.projection_present && !s.projection_lag));
    assert!(!stages[0].has_pending_approval);
    assert!(stages[1].has_pending_approval);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn stage_and_inbox_refuse_unavailable_and_divergent_authority() -> Result<()> {
    let mut f = Fixture::new().await?;
    crate::session_store::get(&f.pool).unwrap().pg.close().await;
    f.unavailable().await;
    f.stop().await;
    f.unavailable().await;
    f.pool = open(&f.file).await?;
    f.pg = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(&f.pool, f.pg.clone()).await?;
    assert_eq!(views(&f.pool).await?, f.control);
    sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{run_id}',to_jsonb($2::TEXT))
        WHERE store_id=$1 AND relation IN ('stage_executions','approvals') AND facts->>'run_id'=$3",
    )
    .bind(&f.id)
    .bind(MISSING)
    .bind(RUN)
    .execute(&f.pg)
    .await?;
    f.unavailable().await;
    sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{run_id}',to_jsonb($2::TEXT))
        WHERE store_id=$1 AND relation IN ('stage_executions','approvals') AND facts->>'run_id'=$3",
    )
    .bind(&f.id)
    .bind(RUN)
    .bind(MISSING)
    .execute(&f.pg)
    .await?;
    assert_eq!(views(&f.pool).await?, f.control);
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'review_source_quarantine',$2,JSONB_BUILD_OBJECT('run_id',$2::TEXT))",
    )
    .bind(&f.id)
    .bind(RUN)
    .execute(&f.pg)
    .await?;
    f.unavailable().await;
    assert!(list_stages_projection(&f.pool, MISSING).await.is_err());
    f.finish().await
}
