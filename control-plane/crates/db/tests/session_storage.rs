//! Fresh PostgreSQL owners, independent observers and cold recovery.
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use db::{
    repos::{provider_sessions as providers, sessions},
    review_storage, session_store,
};
use domain::session::{SessionEvent, SessionEventType, SessionGenerationStatus};
use serde_json::{json, Value};
use sqlx::{AssertSqlSafe, PgPool};
use std::path::Path;

const AT: &str = "2026-12-13T04:05:06+00:00";
const TOKENS: i64 = 4_294_967_297;
const EPOCH: i64 = 7;

fn seed_rows(run: &str) -> [(&'static str, Value); 6] {
    [
        (
            "session_lineages_legacy",
            json!({
                "id":"prior", "run_id":run, "stage_id":"review", "agent_id":"reviewer",
                "lineage_kind":"reused", "previous_session_id":"older", "created_at":AT
            }),
        ),
        (
            "session_lineages",
            json!({
                "id":"line", "run_id":run, "agent_id":"reviewer", "lineage_id":"review-loop",
                "session_reuse_scope":"same_agent_family_within_run", "session_family_id":"family",
                "active_generation_id":"gen", "created_at":AT, "closed_at":null
            }),
        ),
        (
            "session_generations",
            json!({
                "id":"gen", "lineage_id":"line", "generation":1, "invocation_owner_key":"reviewer:1",
                "provider_session_id":"provider", "binding_fingerprint":"binding",
                "rehydrated_from_checkpoint_artifact_id":null, "working_directory":"/workspace/обзор",
                "workspace_mode":"read_only", "runtime_provider":"claude", "runtime_model":"sonnet",
                "status":"active", "turn_count":3, "cumulative_prompt_tokens":TOKENS,
                "cumulative_cost_cents":13, "created_at":AT, "ended_at":null, "end_reason":null,
                "estimated_input_tokens":199, "last_activity_at":AT, "latest_cached_input_tokens":84,
                "latest_output_tokens":18, "latest_model_context_window":200000
            }),
        ),
        (
            "session_events",
            json!({
                "id":"initial", "lineage_id":"line", "generation_id":"gen", "event_type":"created",
                "recorded_at":AT, "details_json":r#"{"text": "обзор", "nested": [1,null]}"#
            }),
        ),
        (
            "provider_sessions",
            json!({
                "provider_session_id":"provider", "run_id":run, "agent_execution_id":null,
                "provider":"claude", "lifecycle_state":"live", "process_id":537,
                "process_start_identity":"fixture-start", "process_fate":"running",
                "process_fate_updated_at":null, "created_at":AT, "updated_at":AT
            }),
        ),
        (
            "provider_cancellation_intents",
            json!({
                "provider_session_id":"provider", "cancellation_epoch":EPOCH, "intent_state":"requested",
                "reason":"operator_cancel", "requested_at_monotonic_ms":4455667788_i64,
                "requested_at_wall_clock":AT, "baseline_sample_id":"sample",
                "shutdown_epoch":null, "shutdown_epoch_assigned_at":null
            }),
        ),
    ]
}

fn event(id: &str) -> SessionEvent {
    SessionEvent {
        id: id.into(),
        lineage_id: "line".into(),
        generation_id: "gen".into(),
        event_type: SessionEventType::Reused,
        recorded_at: AT.parse::<DateTime<Utc>>().unwrap(),
        details_json: Some(r#"{"reason":"continued"}"#.into()),
    }
}

async fn repository(path:&Path)->Result<PgPool> {
    crate::pg_fixture::registered(path.to_str().context("missing test path")?).await
}

struct Fixture {
    dir: tempfile::TempDir,
    pool: PgPool,
    pg: PgPool,
    run: String,
}

impl Fixture {
    async fn seeded() -> Result<Self> {
        Self::with_run(uuid::Uuid::new_v4().to_string()).await
    }

    async fn with_run(run:String)->Result<Self> {
        let dir = tempfile::tempdir()?;
        let pg = crate::pg_fixture::server().await?;
        let pool = repository(&dir.path().join("owner")).await?;
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES('idea','session seed','seed',$1)",
        )
        .bind(AT)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
                     VALUES($1,'idea','running','review','Review','/workspace','/workspace/out',$2)")
            .bind(&run).bind(AT).execute(&mut *tx).await?;
        for (table, row) in seed_rows(&run) {
            let sql=format!("INSERT INTO forge.{table} SELECT * FROM jsonb_populate_record(NULL::forge.{table},$1::jsonb)");
            sqlx::query(AssertSqlSafe(sql))
                .bind(row.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Self { dir, pool, pg, run })
    }

    async fn migrated() -> Result<Self> {
        let fixture = Self::seeded().await?;
        crate::pg_fixture::require_owner(&fixture.pool, fixture.pg.clone()).await?;
        Ok(fixture)
    }

    async fn binding(&self) -> Result<(String, String)> {
        Ok(sqlx::query_as(
            "SELECT store_id,import_sha256 FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    async fn restart(&mut self) -> Result<()> {
        self.pool.close().await;
        self.pool = repository(&self.dir.path().join("owner")).await?;
        crate::pg_fixture::require_owner(&self.pool, self.pg.clone()).await
    }

    async fn check_owner(&self)->Result<()> {
        let (id,hash)=self.binding().await?;
        let (sequence,frontier):(i64,i64)=sqlx::query_as(
            "SELECT s.applied_seq,f.applied_seq FROM public.session_stores s
               JOIN public.execution_frontiers f USING(store_id) WHERE s.store_id=$1")
            .bind(&id).fetch_one(&self.pg).await?;
        assert_eq!(sequence,0);
        assert!(frontier>0);
        assert_eq!(hash,db::evidence_spool::sha256_hex(format!("forge-postgresql-execution-v1:{id}").as_bytes()));
        crate::pg_fixture::require_owner(&self.pool,self.pg.clone()).await
    }

    async fn check_copy(&self) -> Result<()> {
        let (id, digest) = self.binding().await?;
        let remote: String =
            sqlx::query_scalar("SELECT import_sha256 FROM public.session_stores WHERE store_id=$1")
                .bind(&id)
                .fetch_one(&self.pg)
                .await?;
        assert_eq!(remote, digest);
        assert_eq!(digest.len(), 64);
        for (table, expected) in seed_rows(&self.run) {
            let query = format!(
                "SELECT (TO_JSONB(t)-'store_id')::TEXT FROM public.{table} t WHERE store_id=$1"
            );
            let actual: Vec<String> = sqlx::query_scalar(AssertSqlSafe(query))
                .bind(&id)
                .fetch_all(&self.pg)
                .await?;
            assert_eq!(actual.len(), 1, "{table}");
            assert_eq!(
                serde_json::from_str::<Value>(&actual[0])?,
                expected,
                "{table}"
            );
            let layout:(String,String)=sqlx::query_as("SELECT
                (SELECT relkind::text FROM pg_class WHERE oid=to_regclass('public.'||$1)),
                (SELECT relkind::text FROM pg_class WHERE oid=to_regclass('forge.'||$1))")
                .bind(table).fetch_one(&self.pool).await?;
            assert_eq!(layout,("r".into(),"v".into()),"{table}");
        }
        // Both independently checked-out connections see the same owner.
        let mut a = self.pool.acquire().await?;
        let mut b = self.pool.acquire().await?;
        for conn in [&mut a, &mut b] {
            let row: (String, i64, String, i64) = sqlx::query_as(
                "SELECT r.id,g.cumulative_prompt_tokens,p.process_fate,i.cancellation_epoch
                 FROM runs r JOIN session_lineages l ON l.run_id=r.id
                 JOIN session_generations g ON g.id=l.active_generation_id
                 JOIN provider_sessions p ON p.provider_session_id=g.provider_session_id
                 JOIN provider_cancellation_intents i ON i.provider_session_id=p.provider_session_id
                 JOIN session_events e ON e.generation_id=g.id WHERE e.id='initial'",
            )
            .fetch_one(&mut **conn)
            .await?;
            assert_eq!(row, (self.run.clone(), TOKENS, "running".into(), EPOCH));
        }
        Ok(())
    }

    async fn finish(self) -> Result<()> {
        let (id, digest) = self.binding().await?;
        self.pool.close().await;
        let mut tx = self.pg.begin().await?;
        sqlx::query("DELETE FROM public.work_item_completions WHERE store_id=$1")
            .bind(&id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&id).execute(&mut *tx).await?;
        for (table, _) in seed_rows(&self.run).into_iter().rev() {
            let sql = format!("DELETE FROM public.{table} WHERE store_id=$1");
            sqlx::query(AssertSqlSafe(sql))
                .bind(&id)
                .execute(&mut *tx)
                .await?;
        }
        let deleted =
            sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1 AND import_sha256=$2")
                .bind(id)
                .bind(digest)
                .execute(&mut *tx)
                .await?;
        assert_eq!(deleted.rows_affected(), 1);
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn all_six_session_tables_move_once_and_reopen_from_postgres() -> Result<()> {
    let mut f = Fixture::seeded().await?;
    assert!(session_store::bound(&f.pool).await?);
    let original=f.binding().await?;
    f.check_copy().await?;
    let absent:bool=sqlx::query_scalar("SELECT to_regclass('forge.session_mutation_outbox') IS NULL
        AND to_regclass('forge.session_store_binding') IS NULL").fetch_one(&f.pool).await?;
    assert!(absent);
    f.restart().await?;
    assert_eq!(f.binding().await?, original);
    f.check_copy().await?;
    f.check_owner().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn owner_reads_and_cancel_survive_local_pool_starvation_but_not_owner_loss() -> Result<()> {
    use std::time::Duration;
    let mut f = Fixture::migrated().await?;
    let mut connections = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        connections.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        let p = providers::find_by_id(&f.pool, "provider").await?.unwrap();
        assert_eq!(p.process_start_identity.as_deref(), Some("fixture-start"));
        assert_eq!(providers::find_by_run_id(&f.pool, &f.run).await?.len(), 1);
        assert!(providers::find_identity_ambiguous(&f.pool)
            .await?
            .is_empty());
        let intent = providers::find_active_cancellation_intent(&f.pool, "provider")
            .await?
            .unwrap();
        assert_eq!(intent.cancellation_epoch, EPOCH);
        assert_eq!(intent.requested_at_monotonic_ms, 4455667788);
        assert_eq!(
            providers::find_requested_intents_null_shutdown_epoch(&f.pool)
                .await?
                .len(),
            1
        );
        assert!(!providers::hold_identity_ambiguous(&f.pool, "provider", EPOCH + 1).await?);
        assert!(providers::hold_identity_ambiguous(&f.pool, "provider", EPOCH).await?);
        assert!(
            providers::find_active_cancellation_intent(&f.pool, "provider")
                .await?
                .is_none()
        );
        assert_eq!(
            providers::find_cancellation_intents(&f.pool, "provider").await?[0].intent_state,
            "held"
        );
        let holds = providers::find_identity_ambiguous_for_run(&f.pool, &f.run).await?;
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].cancellation_epoch, Some(EPOCH));
        assert_eq!(holds[0].held_reason.as_deref(), Some("operator_cancel"));
        assert_eq!(
            sessions::find_lineage_by_run_and_key(&f.pool, &f.run, "review-loop")
                .await?
                .unwrap()
                .id,
            "line"
        );
        assert_eq!(
            sessions::find_lineage_by_id(&f.pool, "line")
                .await?
                .unwrap()
                .run_id,
            f.run
        );
        assert_eq!(
            sessions::find_lineage_owner_run(&f.pool, "line")
                .await?
                .as_deref(),
            Some(f.run.as_str())
        );
        assert_eq!(
            sessions::find_active_generation(&f.pool, "line")
                .await?
                .unwrap()
                .id,
            "gen"
        );
        let generation = sessions::find_generation_by_id(&f.pool, "gen")
            .await?
            .unwrap();
        assert_eq!(generation.cumulative_prompt_tokens, TOKENS);
        assert_eq!(generation.working_directory, "/workspace/обзор");
        assert_eq!(
            sessions::list_generations_for_lineage(&f.pool, "line")
                .await?
                .len(),
            1
        );
        assert_eq!(sessions::next_generation_number(&f.pool, "line").await?, 2);
        assert_eq!(
            sessions::count_generation_events(&f.pool, "gen", SessionEventType::Created).await?,
            1
        );
        assert_eq!(
            sessions::count_generation_events_for_agent_execution(
                &f.pool,
                "gen",
                SessionEventType::Created,
                "other"
            )
            .await?,
            0
        );
        assert!(sessions::list_live_session_generation_ids(&f.pool)
            .await?
            .contains("gen"));
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("session reads need a local connection")??;
    drop(connections);
    review_storage::backend_for(&f.pool).await?.context("missing owner")?.close().await;
    assert!(providers::find_by_id(&f.pool, "provider").await.is_err());
    assert!(sessions::find_generation_by_id(&f.pool, "gen")
        .await
        .is_err());
    f.restart().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn incompatible_schema_refuses_a_sealed_restore_without_installing_data()->Result<()> {
    let f=Fixture::migrated().await?;
    let path=f.dir.path().join("archive");
    let seal=db::review_storage::recovery::cold::seal_owned(&f.pool,&path,None).await?;
    crate::pg_fixture::newer_schema_refused(&path,&seal).await?;
    f.check_copy().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn restart_rejects_a_different_import_and_keeps_the_original_binding() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let binding = f.binding().await?;
    f.pool.close().await;
    sqlx::query("UPDATE public.session_stores SET import_sha256=REPEAT('0',64) WHERE store_id=$1")
        .bind(&binding.0)
        .execute(&f.pg)
        .await?;
    let error = f.restart().await.unwrap_err();
    assert!(format!("{error:#}").contains("execution_owner_unavailable"),"{error:#}");
    assert!(f.pool.is_closed());
    assert!(sessions::find_generation_by_id(&f.pool, "gen")
        .await
        .is_err());
    sqlx::query("UPDATE public.session_stores SET import_sha256=$2 WHERE store_id=$1")
        .bind(&binding.0)
        .bind(&binding.1)
        .execute(&f.pg)
        .await?;
    f.restart().await?;
    f.check_copy().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn identical_seed_rows_keep_distinct_sessions_and_provider_authority() -> Result<()> {
    let mut f = Fixture::seeded().await?;
    let other=Fixture::with_run(f.run.clone()).await?;
    let (a, a_hash) = f.binding().await?;
    let (b, b_hash) = other.binding().await?;
    assert_ne!(a, b);
    assert_ne!(a_hash,b_hash);
    providers::insert(&f.pool, "new", &f.run, None, "codex").await?;
    assert!(providers::update_lifecycle_state(&f.pool, "new", "live").await?);
    sessions::insert_event(&f.pool, &event("next")).await?;
    let published: (String, String, String) = sqlx::query_as(
        "SELECT p.provider,p.lifecycle_state,e.event_type
         FROM public.provider_sessions p JOIN public.session_events e USING(store_id)
         WHERE p.store_id=$1 AND p.provider_session_id='new' AND e.id='next'",
    )
    .bind(&a)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(published, ("codex".into(), "live".into(), "reused".into()));
    f.check_owner().await?;
    assert!(providers::find_by_id(&other.pool, "new").await?.is_none());
    assert_eq!(
        sessions::count_generation_events(&other.pool, "gen", SessionEventType::Reused).await?,
        0
    );
    assert!(session_store::prepare_prompt(
        &f.pool,
        "foreign",
        Some("gen"),
        "provider",
        None,
        "claude"
    )
    .await
    .is_err());
    assert!(
        session_store::prepare_prompt(&f.pool, &f.run, Some("gen"), "provider", None, "codex")
            .await
            .is_err()
    );
    let generation = sessions::find_generation_by_id(&f.pool, "gen")
        .await?
        .unwrap();
    assert_eq!(
        generation.last_activity_at,
        Some(AT.parse::<DateTime<Utc>>()?)
    );
    session_store::prepare_prompt(&f.pool, &f.run, Some("gen"), "provider", None, "claude").await?;
    f.restart().await?;
    assert_eq!(
        providers::find_by_id(&f.pool, "new")
            .await?
            .unwrap()
            .lifecycle_state,
        "live"
    );
    other.check_copy().await?;
    other.finish().await?;
    f.finish().await
}

async fn stage_event(pool:&PgPool,id:&str)->Result<db::writer::QueuedTransaction> {
    let mut tx=db::writer::begin_repository_transaction(pool,"sessions.insert_event").await?;
    sqlx::query("UPDATE forge.ideas SET title=$1 WHERE id='idea'")
        .bind(id).execute(&mut **tx).await?;
    sessions::insert_event_tx(&mut tx,&event(id)).await?;
    let same_xid:bool=sqlx::query_scalar("SELECT e.xmin=g.xmin
        FROM public.session_events e JOIN public.publication_guards g USING(store_id)
        WHERE e.store_id=current_setting('chainworks.store_id') AND e.id=$1
            AND g.relation='ideas' AND g.identity='idea' AND g.facts->>'title'=$1")
        .bind(id).fetch_one(&mut **tx).await?;
    assert!(same_xid);
    Ok(tx)
}

async fn read_event(f: &Fixture) -> Result<(String, Vec<String>)> {
    let title: String = sqlx::query_scalar("SELECT title FROM forge.ideas WHERE id='idea'")
        .fetch_one(&f.pool)
        .await?;
    let ids = sqlx::query_scalar("SELECT id FROM public.session_events WHERE store_id=$1 AND event_type='reused' ORDER BY id")
        .bind(f.binding().await?.0).fetch_all(&f.pg).await?;
    Ok((title, ids))
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn mixed_rollback_discards_both_writes_and_commit_preserves_both() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    stage_event(&f.pool, "rollback").await?.rollback().await?;
    session_store::flush(&f.pool).await?;
    assert_eq!(read_event(&f).await?, ("session seed".into(), vec![]));
    f.check_owner().await?;
    stage_event(&f.pool, "committed").await?.commit().await?;
    session_store::flush(&f.pool).await?;
    assert_eq!(
        read_event(&f).await?,
        ("committed".into(), vec!["committed".into()])
    );
    f.check_owner().await?;
    f.restart().await?;
    assert_eq!(
        sessions::count_generation_events(&f.pool, "gen", SessionEventType::Reused).await?,
        1
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn restart_after_lost_acknowledgement_skips_an_already_committed_event() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let id = f.binding().await?.0;
    // Stop immediately after the durable commit, before any reads from
    // this command pool. A fresh process must see the exact original xmin.
    stage_event(&f.pool,"ack").await?.commit().await?;
    f.pool.close().await;
    let version = "SELECT xmin::TEXT FROM public.session_events WHERE store_id=$1 AND id='ack'";
    let before:String=sqlx::query_scalar(version).bind(&id).fetch_one(&f.pg).await?;
    f.restart().await?;
    session_store::before_dispatch(&f.pool).await?;
    let retry=stage_event(&f.pool,"ack").await;
    assert!(retry.is_err());
    assert_eq!(read_event(&f).await?,("ack".into(),vec!["ack".into()]));
    let after: String = sqlx::query_scalar(version)
        .bind(&id)
        .fetch_one(&f.pg)
        .await?;
    assert_eq!(after, before, "the PostgreSQL record must not be rewritten");
    assert_eq!(read_event(&f).await?, ("ack".into(), vec!["ack".into()]));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn disconnected_pool_blocks_dispatch_and_restart_delivers_only_committed_work() -> Result<()>
{
    let mut f = Fixture::migrated().await?;
    session_store::before_dispatch(&f.pool).await?;
    stage_event(&f.pool,"committed").await?.commit().await?;
    let interrupted=stage_event(&f.pool,"interrupted").await?;
    drop(interrupted);
    review_storage::backend_for(&f.pool).await?.context("missing owner")?.close().await;
    assert!(session_store::before_dispatch(&f.pool).await.is_err());
    assert!(sessions::insert_event(&f.pool,&event("direct")).await.is_err());
    f.restart().await?;
    session_store::before_dispatch(&f.pool).await?;
    f.check_owner().await?;
    assert_eq!(read_event(&f).await?,("committed".into(),vec!["committed".into()]));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn concurrent_reports_for_one_turn_charge_once_and_only_one_close_wins() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let report = || {
        sessions::update_generation_usage(
            &f.pool,
            "gen",
            "provider",
            4,
            17,
            5,
            216,
            Some(100),
            Some(20),
            Some(200000),
            Utc::now(),
        )
    };
    let (a, b) = tokio::join!(report(), report());
    let rejected = match (a, b) {
        (Ok(()), Err(e)) | (Err(e), Ok(())) => e,
        pair => panic!("expected exactly one accepted usage report, got {pair:?}"),
    };
    assert!(rejected.to_string().contains("session_generation_conflict"));
    let close_a = SessionEvent {
        event_type: SessionEventType::Closed,
        ..event("close-a")
    };
    let close_b = SessionEvent {
        event_type: SessionEventType::Closed,
        ..event("close-b")
    };
    let (a, b) = tokio::try_join!(
        session_store::finish_generation(
            &f.pool,
            &close_a,
            SessionGenerationStatus::Closed,
            "first"
        ),
        session_store::finish_generation(
            &f.pool,
            &close_b,
            SessionGenerationStatus::Closed,
            "second"
        ),
    )?;
    assert_ne!(a, b);
    let (winner, reason) = if a {
        ("close-a", "first")
    } else {
        ("close-b", "second")
    };
    let remote: Vec<(i64, i64, i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT g.turn_count,g.cumulative_prompt_tokens,g.cumulative_cost_cents,g.end_reason,e.id,l.active_generation_id
           FROM public.session_generations g JOIN public.session_lineages l ON (l.store_id,l.id)=(g.store_id,g.lineage_id)
           JOIN public.session_events e ON (e.store_id,e.generation_id)=(g.store_id,g.id)
          WHERE g.store_id=$1 AND g.id='gen' AND e.event_type='closed' AND g.status='closed'",
    ).bind(f.binding().await?.0).fetch_all(&f.pg).await?;
    assert_eq!(
        remote,
        vec![(4, TOKENS + 17, 18, reason.into(), winner.into(), None)]
    );
    f.restart().await?;
    let generation = sessions::find_generation_by_id(&f.pool, "gen")
        .await?
        .unwrap();
    assert_eq!(generation.latest_cached_input_tokens, Some(100));
    assert_eq!(generation.latest_output_tokens, Some(20));
    assert_eq!(generation.status, SessionGenerationStatus::Closed);
    assert_eq!(generation.end_reason.as_deref(), Some(reason));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn identity_hold_survives_restart_and_requires_a_committed_matching_release() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    assert!(providers::hold_identity_ambiguous(&f.pool, "provider", EPOCH).await?);
    assert!(!providers::hold_identity_ambiguous(&f.pool, "provider", EPOCH).await?);
    assert!(session_store::prepare_prompt(
        &f.pool,
        &f.run,
        Some("gen"),
        "provider",
        None,
        "claude"
    )
    .await
    .is_err());
    f.restart().await?;
    let holds = providers::find_identity_ambiguous_for_run(&f.pool, &f.run).await?;
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].cancellation_epoch, Some(EPOCH));
    assert_eq!(holds[0].held_reason.as_deref(), Some("operator_cancel"));
    assert!(
        providers::find_active_cancellation_intent(&f.pool, "provider")
            .await?
            .is_none()
    );
    let mut tx = f.pool.begin().await?;
    assert!(!providers::mark_process_absent_verified_tx(&mut tx, "provider", EPOCH + 1).await?);
    tx.commit().await?;
    let mut tx = f.pool.begin().await?;
    assert!(providers::mark_process_absent_verified_tx(&mut tx, "provider", EPOCH).await?);
    tx.rollback().await?;
    session_store::flush(&f.pool).await?;
    let states = "SELECT p.process_fate,i.intent_state,i.shutdown_epoch
                  FROM public.provider_sessions p JOIN public.provider_cancellation_intents i USING(store_id,provider_session_id)
                  WHERE p.store_id=$1 AND p.provider_session_id='provider' AND i.cancellation_epoch=$2";
    let id = f.binding().await?.0;
    let held: (String, String, Option<i64>) = sqlx::query_as(states)
        .bind(&id)
        .bind(EPOCH)
        .fetch_one(&f.pg)
        .await?;
    assert_eq!(held, ("identity_ambiguous".into(), "held".into(), None));
    let mut tx = f.pool.begin().await?;
    assert!(providers::mark_process_absent_verified_tx(&mut tx, "provider", EPOCH).await?);
    tx.commit().await?;
    session_store::flush(&f.pool).await?;
    let released: (String, String, Option<i64>) = sqlx::query_as(states)
        .bind(&id)
        .bind(EPOCH)
        .fetch_one(&f.pg)
        .await?;
    assert_eq!(
        released,
        ("absent_verified".into(), "requested".into(), None)
    );
    f.check_owner().await?;
    f.restart().await?;
    let active = providers::find_active_cancellation_intent(&f.pool, "provider")
        .await?
        .unwrap();
    assert_eq!(active.cancellation_epoch, EPOCH);
    assert_eq!(active.intent_state, "requested");
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn mixed_reset_cannot_commit_over_a_concurrent_generation_close() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let mut reset=f.pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ").await?;
    let status:String=sqlx::query_scalar("SELECT status FROM session_generations WHERE id='gen'")
        .fetch_one(&mut *reset).await?;
    assert_eq!(status,"active");
    let closed = SessionEvent {
        event_type: SessionEventType::Closed,
        ..event("end")
    };
    assert!(
        session_store::finish_generation(
            &f.pool,
            &closed,
            SessionGenerationStatus::Closed,
            "completed"
        )
        .await?
    );
    sqlx::query("UPDATE forge.ideas SET title='stale-reset' WHERE id='idea'").execute(&mut *reset).await?;
    let lost=sessions::end_generation_tx(&mut reset,"gen",SessionGenerationStatus::Reset,"operator",Utc::now()).await;
    assert!(lost.is_err(),"a stale generation overwrote the winner");
    reset.rollback().await?;
    f.restart().await?;
    f.check_owner().await?;
    assert_ne!(read_event(&f).await?.0, "stale-reset");
    assert_eq!(
        sessions::find_generation_by_id(&f.pool, "gen")
            .await?
            .unwrap()
            .status,
        SessionGenerationStatus::Closed
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn generation_activation_and_turn_commit_are_atomic() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let mut generation = sessions::find_generation_by_id(&f.pool, "gen")
        .await?
        .unwrap();
    generation.id = "second".into();
    generation.generation += 1;
    generation.provider_session_id = None;
    generation.turn_count = 0;
    let created = SessionEvent {
        generation_id: generation.id.clone(),
        event_type: SessionEventType::Created,
        ..event("activate")
    };
    sessions::activate_generation(&f.pool, &generation, &created).await?;
    assert!(
        sessions::activate_generation(&f.pool, &generation, &created)
            .await
            .is_err()
    );
    // A terminal report cannot create a missing prompt binding, advance
    // another provider's generation or charge a second time on replay.
    for (prepare_now, run, provider, ok) in [
        (false, f.run.as_str(), "claude", false),
        (true, "other", "claude", false),
        (false, f.run.as_str(), "codex", false),
        (false, f.run.as_str(), "claude", true),
        (false, f.run.as_str(), "claude", false),
    ] {
        if prepare_now {
            session_store::prepare_prompt(
                &f.pool,
                &f.run,
                Some("second"),
                "live",
                Some("execution"),
                "claude",
            )
            .await?;
        }
        let result = sessions::complete_turn(
            &f.pool,
            "second",
            "live",
            1,
            15,
            2,
            100,
            None,
            None,
            None,
            Utc::now(),
            "line",
            run,
            "execution",
            provider,
        )
        .await;
        assert_eq!(
            result.is_ok(),
            ok,
            "terminal report for {run}/{provider}: {result:?}"
        );
    }
    f.restart().await?;
    let second = sessions::find_active_generation(&f.pool, "line")
        .await?
        .unwrap();
    assert_eq!(second.id, "second");
    assert_eq!(second.cumulative_prompt_tokens, TOKENS + 15);
    assert_eq!(second.turn_count, 1);
    f.check_owner().await?;
    f.finish().await
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
