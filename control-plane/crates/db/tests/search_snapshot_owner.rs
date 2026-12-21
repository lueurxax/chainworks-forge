//! An independent execution pool lets the index stay online while its
//! snapshot owner is unavailable. Use a disposable PostgreSQL fixture only.
use anyhow::{Context, Result};
use db::{
    repos::{
        review_source_access::{self as access, PolicyRule, Recipient},
        workflow_outputs::{self as outputs, CommitOutputs},
    },
    review_storage::{self as storage, search},
    session_store,
    writer::{begin_repository_transaction, DbWriter},
};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use sqlx::{PgPool};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

struct Fixture {
    _dir: tempfile::TempDir,
    url: String,
    pool: PgPool,
    writer: Arc<DbWriter>,
    index: PgPool,
    owner: PgPool,
    store: String,
    run: RunId,
}

async fn postgres() -> Result<PgPool> {
    crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(5)).await
}

fn query(text: &str, cursor: Option<String>) -> search::SearchRequest {
    search::SearchRequest {
        query: text.into(),
        language: "auto".into(),
        review_pass_id: None,
        limit: 1,
        cursor,
    }
}

impl Fixture {
    async fn new(remote_index: bool, hits: usize) -> Result<Self> {
        let fixture = Self::unprojected(remote_index, hits).await?;
        let events: Vec<i64> = sqlx::query_scalar(
            "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 ORDER BY event_id",
        )
        .bind(fixture.run.to_string())
        .fetch_all(&fixture.pool)
        .await?;
        for event in events {
            search::project_event(&fixture.pool, event).await?;
        }
        Ok(fixture)
    }

    async fn unprojected(remote_index: bool, hits: usize) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let url = format!(
            "{}",
            dir.path().join("control.sqlite").display()
        );
        let pool = crate::pg_fixture::registered(&url).await?;
        let index = postgres().await?;
        storage::verify_backend(&index).await?;
        let owner = storage::backend_for(&pool).await?.context("missing owner")?;
        crate::pg_fixture::require_owner(&pool, owner.clone()).await?;
        let writer = db::writer::shared_writer_for(&pool).await.context("missing writer")?;
        storage::install_backend(&pool, index.clone()).await?;
        let store =
            sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
                .fetch_one(&pool)
                .await?;
        let idea = IdeaId::new().to_string();
        let run = RunId::new();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'cursor','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
                     VALUES($1,$2,'review_storage','review_storage','unused','unused','now')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query(
            "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                     VALUES($1,$2,'review','review','running','now')",
        )
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;
        if remote_index {
            crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
        }
        for i in 0..hits {
            let name = format!("proposal_review_cursor_{i}");
            let values = BTreeMap::from([(name.clone(), format!("finding privatebody {i}"))]);
            outputs::commit(
                &pool,
                &CommitOutputs {
                    run_id: run,
                    stage_execution_id: &stage,
                    agent_execution_id: None,
                    expected_generation: outputs::current_generation(&pool, run).await?,
                    idempotency_key: &name,
                    inputs: &[],
                    outputs: &values,
                },
            )
            .await?;
        }
        Ok(Self {
            _dir: dir,
            url,
            pool,
            writer,
            index,
            owner,
            store,
            run,
        })
    }

    fn reader(&self, name: &str) -> Recipient {
        Recipient::Principal {
            run_id: self.run,
            principal_id: name.into(),
        }
    }

    async fn counts(&self) -> Result<(i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM public.review_storage_search_snapshots WHERE store_id=$1),
                    (SELECT COUNT(*) FROM public.review_storage_search_continuations WHERE store_id=$1)",
        ).bind(&self.store).fetch_one(&self.index).await?)
    }

    async fn no_local_copy(&self) -> Result<()> {
        let tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_catalog.pg_class WHERE relnamespace='forge'::regnamespace
             AND relname IN ('review_storage_search_snapshots','review_storage_search_continuations')",
        ).fetch_one(&self.pool).await?;
        assert_eq!(tables, 0);
        Ok(())
    }

    async fn finish(self) -> Result<()> {
        self.writer.shutdown().await;
        self.pool.close().await;
        self.owner.close().await;
        sqlx::query("DELETE FROM public.review_storage_search_snapshots WHERE store_id=$1")
            .bind(&self.store)
            .execute(&self.index)
            .await?;
        assert_eq!(self.counts().await?, (0, 0));
        self.index.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_replays_after_owner_outage_and_restart_on_both_indexes() -> Result<()> {
    for remote_index in [false, true] {
        let mut f = Fixture::new(remote_index, 4).await?;
        let who = f.reader("reader");
        let initial = query("finding", None);
        let page = search::search(&f.pool, &who, &initial).await?;
        assert_eq!(page.total, 4);
        let cursor = page.next_cursor.context("missing cursor")?;
        let resume = query("finding", Some(cursor.clone()));
        let second = search::search(&f.pool, &who, &resume).await?;
        assert!(second.next_cursor.is_some());
        assert_eq!(second.position, page.position);
        let payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM public.review_storage_search_snapshots WHERE store_id=$1",
        )
        .bind(&f.store)
        .fetch_one(&f.index)
        .await?;
        assert!(!payload.contains("privatebody"));
        assert_eq!(f.counts().await?, (1, 2));
        f.no_local_copy().await?;
        f.owner.close().await;
        assert!(search::latest_snapshot_metadata(&f.pool, f.run)
            .await
            .is_err());
        for request in [&initial, &resume] {
            assert!(search::search(&f.pool, &who, request).await.is_err());
        }
        f.no_local_copy().await?;
        assert_eq!(f.counts().await?, (1, 2));

        f.writer.shutdown().await;
        f.pool.close().await;
        assert!(search::search(&f.pool, &who, &resume).await.is_err());
        f.pool = crate::pg_fixture::registered(&f.url).await?;
        f.writer = db::writer::shared_writer_for(&f.pool).await.context("missing writer")?;
        f.owner = storage::backend_for(&f.pool).await?.context("missing owner")?;
        storage::install_backend(&f.pool, f.index.clone()).await?;
        crate::pg_fixture::require_owner(&f.pool, f.owner.clone()).await?;
        f.no_local_copy().await?;
        let replay = search::search(&f.pool, &who, &resume).await?;
        assert_eq!(replay.position, second.position);
        assert_eq!(replay.next_cursor, second.next_cursor);
        assert_eq!(replay.hits, second.hits);
        let (_, coverage, position) = search::latest_snapshot_metadata(&f.pool, f.run)
            .await?
            .context("missing rollout metadata")?;
        assert_eq!(coverage, second.coverage);
        assert_eq!(position, second.position);
        assert_eq!(
            search::search(&f.pool, &who, &initial).await?.next_cursor,
            Some(cursor.clone())
        );
        assert_eq!(f.counts().await?, (1, 2));
        for (reader, request) in [
            (f.reader("other"), resume.clone()),
            (who.clone(), query("other", Some(cursor))),
        ] {
            assert_eq!(
                search::search(&f.pool, &reader, &request)
                    .await
                    .unwrap_err()
                    .to_string(),
                "search_snapshot_expired"
            );
        }
        access::configure(
            &f.pool,
            f.run,
            0,
            &[PolicyRule {
                recipient: who.clone(),
                source_name: "proposal_review_cursor_0".into(),
                allowed: false,
            }],
        )
        .await?;
        assert_eq!(
            search::search(&f.pool, &who, &resume)
                .await
                .unwrap_err()
                .to_string(),
            "search_snapshot_expired"
        );
        assert!(search::latest_snapshot_metadata(&f.pool, f.run)
            .await?
            .is_none());
        let reduced = search::search(&f.pool, &who, &initial).await?;
        assert_eq!(reduced.total, 3);
        let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
        sqlx::query("UPDATE review_storage_routes SET epoch=epoch+1 WHERE run_id=$1")
            .bind(f.run.to_string())
            .execute(&mut **tx)
            .await?;
        tx.commit().await?;
        let changed = query("finding", reduced.next_cursor);
        assert!(search::latest_snapshot_metadata(&f.pool, f.run)
            .await?
            .is_none());
        assert_eq!(
            search::search(&f.pool, &who, &changed)
                .await
                .unwrap_err()
                .to_string(),
            "search_snapshot_expired"
        );
        f.finish().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn search_waits_for_confirmed_control_commit_before_selecting_a_route() -> Result<()> {
    for remote in [false, true] {
        let f = Fixture::new(remote, 3).await?;
        // The frontier is already pinned at begin. Block the actual
        // COMMIT, after the update, with an owner-scoped deferred trigger.
        let barrier = crate::pg_fixture::WriteProbe::at_commit(
            &f.pool, "execution_frontiers", "UPDATE", "NEW.applied_seq > OLD.applied_seq",
            "PERFORM pg_advisory_xact_lock(hashtextextended(NEW.store_id, 115083))", true,
        ).await?;
        let mut lock = f.index.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 115083))")
            .bind(&f.store)
            .execute(&mut *lock)
            .await?;
        let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
        let updated = sqlx::query("UPDATE runs SET current_state='review' WHERE id=$1")
            .bind(f.run.to_string())
            .execute(&mut **tx)
            .await?;
        assert_eq!(updated.rows_affected(), 1);
        let backend: i32 = sqlx::query_scalar("SELECT PG_BACKEND_PID()")
            .fetch_one(&mut *lock).await?;
        let commit = tokio::spawn(async move { tx.commit().await });

        // Observe the blocked commit instead of assuming when its uncertain interval starts.
        tokio::time::timeout(Duration::from_secs(2), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                 WHERE $1=ANY(PG_BLOCKING_PIDS(pid)))",
            )
            .bind(backend)
            .fetch_one(&f.index)
            .await?
            {
                anyhow::ensure!(!commit.is_finished(), "control commit bypassed the postgres lock");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await.context("expected blocked control commit")??;

        let pool = f.pool.clone();
        let reader = f.reader("reader");
        let mut reading = Box::pin(async move {
            search::search(&pool, &reader, &query("finding", None)).await
        });
        let early = tokio::time::timeout(Duration::from_millis(100), &mut reading).await;
        lock.commit().await?;
        commit.await??;
        assert!(early.is_err(), "search returned before the control commit was confirmed");
        let page = tokio::time::timeout(Duration::from_secs(2), reading).await??;
        assert_eq!(page.total, 3, "the confirmed corpus must remain complete");
        barrier.remove().await?;
        f.finish().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn search_rechecks_a_concurrent_native_transition_without_replacing_the_policy() -> Result<()>
{
    for changed_policy in [false, true] {
        let f = Fixture::new(false, 3).await?;
        let reader = f.reader("reader");
        let version = access::configure(&f.pool, f.run, 0, &[]).await?;
        let mut transition = f.owner.begin().await?;
        // A native transition updates both run images without advancing the
        // control frontier. Hold its row locks until the last page check.
        let changed = sqlx::query(
            "UPDATE public.publication_guards
             SET facts=jsonb_set(facts,'{current_state}',to_jsonb('next'::text))
             WHERE store_id=$1 AND relation IN ('runs','control_runs') AND identity=$2",
        )
        .bind(&f.store)
        .bind(f.run.to_string())
        .execute(&mut *transition)
        .await?;
        assert_eq!(changed.rows_affected(), 2);
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *transition)
            .await?;
        let pool = f.pool.clone();
        let task =
            tokio::spawn(
                async move { search::search(&pool, &reader, &query("finding", None)).await },
            );
        tokio::time::timeout(Duration::from_secs(1), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                 WHERE $1=ANY(pg_blocking_pids(pid)) AND query LIKE '%review_storage_admission%')",
            )
            .bind(pid)
            .fetch_one(&f.index)
            .await?
            {
                anyhow::ensure!(!task.is_finished(), "guarded page released before row lock");
                tokio::task::yield_now().await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("search did not reach the guarded delivery statement")??;
        assert_eq!(f.counts().await?, (1, 1));
        if changed_policy {
            // Even another allowing policy invalidates this reserved page.
            let changed = sqlx::query(
                "UPDATE public.publication_guards
                 SET facts=jsonb_set(facts,'{version}',to_jsonb($3::bigint))
                 WHERE store_id=$1 AND identity=$2
                   AND relation IN ('review_source_access_policies','control_review_source_access_policies')",
            )
            .bind(&f.store)
            .bind(f.run.to_string())
            .bind(version + 1)
            .execute(&mut *transition)
            .await?;
            assert_eq!(changed.rows_affected(), 2);
        }
        transition.commit().await?;
        let result = task.await?;
        if changed_policy {
            assert_eq!(result.unwrap_err().to_string(), "search_snapshot_expired");
            assert_eq!(f.counts().await?, (0, 0));
        } else {
            let page = result?;
            assert_eq!(page.total, 3);
            assert!(page.next_cursor.is_some());
            assert_eq!(f.counts().await?, (1, 1));
        }
        f.finish().await?;
    }
    Ok(())
}

async fn wait_for_readers(lock: &mut sqlx::PgConnection, count: i64) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT COUNT(*) >= $1 FROM pg_locks
             WHERE (locktype='advisory' OR
                    (locktype='relation' AND relation='public.workflow_output_versions'::regclass
                     AND mode='AccessShareLock')) AND NOT granted
               AND PG_BACKEND_PID() = ANY(PG_BLOCKING_PIDS(pid))",
        )
        .bind(count)
        .fetch_one(&mut *lock)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("expected blocked PostgreSQL readers")?
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn search_graph_preparation_yields_to_policy_writer_before_delivery() -> Result<()> {
    let f = Fixture::new(true, 3).await?;
    // Queue the restore lock behind retention, before final graph preparation.
    let mut retention = f.index.begin().await?;
    sqlx::query("SELECT PG_ADVISORY_XACT_LOCK(HASHTEXTEXTENDED($1,7732191))")
        .bind(&f.store)
        .execute(&mut *retention)
        .await?;
    let pool = f.pool.clone();
    let reader = f.reader("reader");
    let task =
        tokio::spawn(async move { search::search(&pool, &reader, &query("finding", None)).await });
    wait_for_readers(&mut retention, 1).await?;
    let mut lock = f.index.begin().await?;
    let pid: i32 = sqlx::query_scalar("SELECT PG_BACKEND_PID()")
        .fetch_one(&mut *lock)
        .await?;
    {
        let acquire = sqlx::query("SELECT PG_ADVISORY_XACT_LOCK(HASHTEXTEXTENDED($1,0))")
            .bind(&f.store)
            .execute(&mut *lock);
        tokio::pin!(acquire);
        tokio::select! {
            _ = &mut acquire => anyhow::bail!("retention lost its namespace lock"),
            result = tokio::time::timeout(Duration::from_secs(1), async {
                while !sqlx::query_scalar::<_, bool>("SELECT CARDINALITY(PG_BLOCKING_PIDS($1)) > 0")
                    .bind(pid).fetch_one(&f.index).await?
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok::<_, anyhow::Error>(())
            }) => result??,
        }
        retention.commit().await?;
        acquire.await?;
    }
    wait_for_readers(&mut lock, 1).await?;
    assert_eq!(f.counts().await?, (1, 1));
    // The restore lock now fences both writers and readers. Switch to a
    // barrier on the actual graph input before allowing a writer to enter.
    // The search has already recorded the continuation but must recheck
    // policy before any response leaves the transaction.
    let mut graph = f.index.begin().await?;
    sqlx::query("LOCK TABLE public.workflow_output_versions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *graph).await?;
    lock.rollback().await?;
    wait_for_readers(&mut graph, 1).await?;
    let mut write = tokio::time::timeout(
        Duration::from_secs(1),
        begin_repository_transaction(&f.pool, "review_storage.route"),
    )
    .await
    .context("search preparation blocked the policy writer")??;
    sqlx::query(
        "INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at)
                 VALUES($1,1,'[]','now')",
    )
    .bind(f.run.to_string())
    .execute(&mut **write)
    .await?;
    graph.rollback().await?;
    write.commit().await?;
    assert_eq!(
        task.await?.unwrap_err().to_string(),
        "search_snapshot_expired"
    );
    assert_eq!(f.counts().await?, (0, 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_rechecks_policy_and_admission_after_postgres_commit() -> Result<()> {
    let f = Fixture::new(false, 3).await?;
    for revoke in [false, true] {
        sqlx::query("UPDATE review_storage_admission SET search_enabled=1, revision=revision+1")
            .execute(&f.pool)
            .await?;
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM review_storage_admission")
            .fetch_one(&f.pool)
            .await?;
        let mut held = begin_repository_transaction(&f.pool, "review_storage.route").await?;
        let pool = f.pool.clone();
        let who = f.reader("reader");
        let task = tokio::spawn(async move {
            search::search_with_admission(&pool, &who, &query("finding", None), revision).await
        });
        // The PostgreSQL snapshot and continuation must commit even while
        // another task holds SQLite. The page itself must not be delivered.
        tokio::time::timeout(Duration::from_secs(5), async {
            while f.counts().await? != (1, 1) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        assert!(!task.is_finished());
        if revoke {
            let rules = serde_json::to_string(&[PolicyRule {
                recipient: f.reader("reader"),
                source_name: "proposal_review_cursor_0".into(),
                allowed: false,
            }])?;
            sqlx::query(
                "INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at)
                         VALUES($1,1,$2,'now')",
            )
            .bind(f.run.to_string())
            .bind(rules)
            .execute(&mut **held)
            .await?;
        } else {
            sqlx::query("UPDATE review_storage_admission SET search_enabled=0,revision=revision+1")
                .execute(&mut **held)
                .await?;
        }
        held.commit().await?;
        let error = task.await?.unwrap_err().to_string();
        assert_eq!(
            error,
            if revoke {
                "search_snapshot_expired"
            } else {
                "search_quality_proof_required"
            }
        );
        assert_eq!(f.counts().await?, (0, 0));
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_expiry_and_concurrent_budget_are_store_scoped() -> Result<()> {
    let f = Fixture::new(false, 2).await?;
    let who = f.reader("reader");
    let request = query("finding", None);
    let first = search::search(&f.pool, &who, &request).await?;
    let first_cursor = first.next_cursor.context("missing cursor")?;
    let expires: i64 = sqlx::query_scalar(
        "SELECT expires_at_ms FROM public.review_storage_search_snapshots WHERE store_id=$1",
    )
    .bind(&f.store)
    .fetch_one(&f.index)
    .await?;
    let reused = search::search(&f.pool, &who, &request).await?;
    assert_eq!(reused.position, first.position);
    let deadline: i64 = sqlx::query_scalar(
        "SELECT expires_at_ms FROM public.review_storage_search_snapshots WHERE store_id=$1",
    )
    .bind(&f.store)
    .fetch_one(&f.index)
    .await?;
    assert_eq!(deadline, expires);
    sqlx::query(
        "UPDATE public.review_storage_search_snapshots SET expires_at_ms=0 WHERE store_id=$1",
    )
    .bind(&f.store)
    .execute(&f.index)
    .await?;
    assert_eq!(
        search::search(&f.pool, &who, &query("finding", Some(first_cursor)))
            .await
            .unwrap_err()
            .to_string(),
        "search_snapshot_expired"
    );
    for i in 0..127 {
        search::search(&f.pool, &who, &query(&format!("distinct{i}"), None)).await?;
    }
    assert_eq!(f.counts().await?, (127, 0));
    let a = query("competitiveone", None);
    let b = query("competitivetwo", None);
    let (a, b) = tokio::join!(
        search::search(&f.pool, &who, &a),
        search::search(&f.pool, &who, &b)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        a.err().or_else(|| b.err()).unwrap().to_string(),
        "search_overloaded"
    );
    assert_eq!(f.counts().await?, (128, 0));
    search::search(&f.pool, &f.reader("other"), &request).await?;
    assert_eq!(f.counts().await?, (129, 1));
    f.finish().await
}

// A blocked local checkout must fail the test before the pool's acquisition deadline.
const PROJECT_DEADLINE: Duration = Duration::from_secs(5);

impl Fixture {
    async fn hold_local(&self) -> Result<Vec<sqlx::pool::PoolConnection<sqlx::Postgres>>> {
        let mut held = Vec::new();
        for _ in 0..self.pool.options().get_max_connections() {
            held.push(self.pool.acquire().await?);
        }
        Ok(held)
    }

    async fn stream(&self) -> Result<String> {
        let current = session_store::connection::identity(&mut *self.pool.acquire().await?).await?;
        anyhow::ensure!(current == self.store, "search stream changed owners");
        Ok(current)
    }

    async fn remote_progress(&self, database: &str) -> Result<(i64, Vec<i64>, Vec<i64>)> {
        Ok(sqlx::query_as(
            "SELECT COALESCE((SELECT checkpoint FROM review_storage_projection_cursors_v1
                              WHERE database_id=$1),0),
                    ARRAY(SELECT event_id FROM review_storage_projection_events_v1
                          WHERE database_id=$1 ORDER BY event_id),
                    ARRAY(SELECT generation FROM review_storage_search_applied
                          WHERE store_id=$1 AND run_id=$2 ORDER BY generation)",
        )
        .bind(database)
        .bind(self.run.to_string())
        .fetch_one(&self.index)
        .await?)
    }

    async fn no_local_ack(&self) -> Result<()> {
        let absent: bool = sqlx::query_scalar(
            "SELECT to_regclass('forge.review_storage_projection_acks') IS NULL
                    AND to_regclass('forge.review_storage_projection_state') IS NULL
                    AND to_regclass('public.review_storage_projection_acks') IS NULL
                    AND to_regclass('public.review_storage_projection_state') IS NULL",
        ).fetch_one(&self.pool).await?;
        assert!(absent);
        Ok(())
    }

    async fn reopen(&mut self) -> Result<()> {
        self.writer.shutdown().await;
        self.pool.close().await;
        self.owner.close().await;
        self.index.close().await;
        self.pool = crate::pg_fixture::registered(&self.url).await?;
        self.writer = db::writer::shared_writer_for(&self.pool).await.context("missing writer")?;
        self.owner = storage::backend_for(&self.pool).await?.context("missing owner")?;
        self.index = postgres().await?;
        storage::install_backend(&self.pool, self.index.clone()).await?;
        crate::pg_fixture::require_owner(&self.pool, self.owner.clone()).await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_project_event_keeps_a_contiguous_remote_prefix_across_owner_loss_and_restart(
) -> Result<()> {
    let mut f = Fixture::unprojected(true, 2).await?;
    let database = f.stream().await?;
    let held = f.hold_local().await?;
    for _ in 0..2 {
        let checkpoint = tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 2))
            .await
            .context("projection waited for a local connection")??;
        assert_eq!(checkpoint, 0);
        assert_eq!(f.remote_progress(&database).await?, (0, vec![2], vec![2]));
    }
    // The index is still available. A lost execution owner must fence a new ack.
    f.owner.close().await;
    let failed = tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 1))
        .await
        .context("owner loss caused a local fallback")?;
    assert!(failed.is_err());
    assert_eq!(f.remote_progress(&database).await?, (0, vec![2], vec![2]));
    drop(held);
    f.no_local_ack().await?;
    f.reopen().await?;
    let who = f.reader("reader");
    let incomplete = search::search(&f.pool, &who, &query("finding", None)).await?;
    assert_eq!(incomplete.coverage, "lagging");
    let held = f.hold_local().await?;
    let checkpoint = tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 1))
        .await
        .context("gap closure waited for a local connection")??;
    assert_eq!(checkpoint, 2);
    let complete = (2, vec![1, 2], vec![1, 2]);
    assert_eq!(f.remote_progress(&database).await?, complete);
    drop(held);
    f.no_local_ack().await?;
    f.reopen().await?;
    assert_eq!(f.remote_progress(&database).await?, complete);
    let page = search::search(&f.pool, &who, &query("privatebody", None)).await?;
    assert_eq!(page.total, 2);
    assert_eq!(page.coverage, "complete");
    assert_eq!(page.hits[0].run_id, f.run.to_string());
    f.no_local_ack().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_projector_recovers_a_missing_event_and_tail_without_local_connections(
) -> Result<()> {
    let mut f = Fixture::unprojected(true, 3).await?;
    let database = f.stream().await?;
    assert_eq!(search::project_event(&f.pool, 2).await?, 0);
    f.reopen().await?;
    assert_eq!(f.remote_progress(&database).await?, (0, vec![2], vec![2]));
    let held = f.hold_local().await?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(search::run_projector(f.pool.clone(), shutdown));
    let expected = (3, vec![1, 2, 3], vec![1, 2, 3]);
    let replay = tokio::time::timeout(PROJECT_DEADLINE, async {
        while f.remote_progress(&database).await? != expected {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    stop.send(true)?;
    let stopped = tokio::time::timeout(PROJECT_DEADLINE, worker).await;
    drop(held);
    replay.context("worker did not close the remote gap with the local pool held")??;
    stopped.context("worker shutdown required a local connection")??;
    f.no_local_ack().await?;
    let page = search::search(&f.pool, &f.reader("reader"), &query("finding", None)).await?;
    assert_eq!(page.total, 3);
    assert_eq!(page.coverage, "complete");
    assert_eq!(f.remote_progress(&database).await?, expected);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_projector_rejects_a_divergent_fragment_and_indexes_exact_sources_after_repair(
) -> Result<()> {
    use db::evidence_spool::sha256_hex;
    use domain::review_context::{ReviewItemDecisionV1, SourceReference};

    let f = Fixture::unprojected(true, 0).await?;
    let database = f.stream().await?;
    let stage: String = sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=$1")
        .bind(f.run.to_string())
        .fetch_one(&f.pool)
        .await?;
    let proposal = "ordinaryunindexed";
    let source = SourceReference {
        run_id: f.run,
        name: "proposal_current".into(),
        producing_generation: 1,
        source_sha256: sha256_hex(proposal.as_bytes()),
    };
    let item = serde_json::json!({
        "item_id":"item-a", "item_revision":1, "review_pass_id":"initial",
        "reviewed_proposal":source, "text":"originalfinding"
    });
    let decision: ReviewItemDecisionV1 = serde_json::from_value(serde_json::json!({
        "schema_version":1, "run_id":f.run, "source_review_pass_id":"initial",
        "item_id":"item-a", "item_revision":1, "reviewed_proposal":source,
        "issuer":{"type":"reviewer","agent_execution_id":"fixture-reviewer"},
        "review_pass_id":"followup", "decision_id":"decision-a",
        "expected_previous_decision_id":null,
        "criterion_results":[{"criterion_id":"criterion-a","status":"open",
                              "basis":"fragmentfinding","evidence":[]}]
    }))?;
    let fragment_hash = sha256_hex(&serde_json::to_vec(&decision)?);
    let review = serde_json::json!({
        "items":[item], "review_item_decisions":[decision]
    })
    .to_string();
    let review_source = SourceReference {
        run_id: f.run,
        name: "proposal_review_fragments".into(),
        producing_generation: 2,
        source_sha256: sha256_hex(review.as_bytes()),
    };
    for (reference, body, inputs) in [
        (&source, proposal, vec![]),
        (&review_source, review.as_str(), vec![source.name.clone()]),
    ] {
        outputs::commit(
            &f.pool,
            &CommitOutputs {
                run_id: f.run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: reference.producing_generation - 1,
                idempotency_key: &reference.name,
                inputs: &inputs,
                outputs: &BTreeMap::from([(reference.name.clone(), body.to_owned())]),
            },
        )
        .await?;
    }

    let held = f.hold_local().await?;
    assert_eq!(
        tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 1)).await??,
        1
    );
    // Alter only the accepted fragment digest. The body and manifest remain intact.
    let change = "UPDATE public.publication_decisions SET sha256=$4
                  WHERE store_id=$1 AND run_id=$2 AND generation=2
                    AND decision_id='decision-a' AND selector='/review_item_decisions/0'
                    AND sha256=$3";
    let corrupt = "0".repeat(64);
    let changed = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(&fragment_hash)
        .bind(&corrupt)
        .execute(&f.index)
        .await?;
    assert_eq!(changed.rows_affected(), 1);
    let error = tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 2))
        .await?
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<storage::StorageError>(),
            Some(storage::StorageError::Integrity)
        ),
        "{error:#}"
    );
    assert_eq!(f.remote_progress(&database).await?, (1, vec![1], vec![1]));
    let indexed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_search_segments WHERE run_id=$1")
            .bind(f.run.to_string())
            .fetch_one(&f.index)
            .await?;
    assert_eq!(indexed, 0);

    let restored = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(&corrupt)
        .bind(&fragment_hash)
        .execute(&f.index)
        .await?;
    assert_eq!(restored.rows_affected(), 1);
    assert_eq!(
        tokio::time::timeout(PROJECT_DEADLINE, search::project_event(&f.pool, 2)).await??,
        2
    );
    assert_eq!(
        f.remote_progress(&database).await?,
        (2, vec![1, 2], vec![1, 2])
    );
    drop(held);
    f.no_local_ack().await?;

    let rows: Vec<(i64, String, String, String, i64, String, String)> = sqlx::query_as(
        "SELECT generation,name,pass_id,item_id,item_revision,body,sources_json
         FROM review_storage_search_segments WHERE run_id=$1 ORDER BY pass_id COLLATE \"C\"",
    )
    .bind(f.run.to_string())
    .fetch_all(&f.index)
    .await?;
    assert_eq!(rows.len(), 2);
    let expected_sources = vec![review_source.clone(), source.clone()];
    for ((generation, name, pass, id, revision, body, sources), (expected_pass, expected_body)) in
        rows.into_iter().zip([
            ("followup", serde_json::to_value(decision)?),
            ("initial", item),
        ])
    {
        assert_eq!((generation, name), (2, review_source.name.clone()));
        assert_eq!(
            (pass.as_str(), id.as_str(), revision),
            (expected_pass, "item-a", 1)
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body)?,
            expected_body
        );
        assert_eq!(
            serde_json::from_str::<Vec<SourceReference>>(&sources)?,
            expected_sources
        );
    }
    let who = f.reader("reader");
    let request = query("fragmentfinding", None);
    let page = search::search(&f.pool, &who, &request).await?;
    assert_eq!(page.total, 1);
    assert_eq!(page.hits[0].sources, expected_sources);
    access::configure(
        &f.pool,
        f.run,
        0,
        &[PolicyRule {
            recipient: who.clone(),
            source_name: source.name,
            allowed: false,
        }],
    )
    .await?;
    let denied = search::search(&f.pool, &who, &request).await?;
    assert_eq!(denied.total, 0);
    assert!(denied.hits.is_empty());
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_releases_with_all_command_connections_occupied_and_rejects_same_version_policy_substitution(
) -> Result<()> {
    use sqlx::Connection;

    let f = Fixture::new(true, 3).await?;
    let reader = f.reader("reader");
    let request = query("finding", None);
    let held = crate::pg_fixture::occupy(&f.pool).await?;
    let result = tokio::time::timeout(
        Duration::from_millis(1500),
        search::search(&f.pool, &reader, &request),
    )
    .await;
    drop(held);
    let page = result.context("bound search waited for a command connection")??;
    assert_eq!(page.total, 3);
    assert_eq!(page.coverage, "complete");
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].run_id, f.run.to_string());

    let mut rule = PolicyRule {
        recipient: reader.clone(),
        source_name: "proposal_review_cursor_0".into(),
        allowed: true,
    };
    let version = access::configure(&f.pool, f.run, 0, std::slice::from_ref(&rule)).await?;
    let original = serde_json::to_string(std::slice::from_ref(&rule))?;
    rule.allowed = false;
    let replacement = serde_json::to_string(std::slice::from_ref(&rule))?;
    // Change only the policy image, preserving the version observed by readers.
    let swap = "UPDATE public.publication_guards
                SET facts=jsonb_set(facts,'{rules_json}',to_jsonb($5::text),false)
                WHERE store_id=$1 AND relation='review_source_access_policies'
                  AND identity=$2 AND facts->>'run_id'=$2
                  AND (facts->>'version')::bigint=$3 AND facts->>'rules_json'=$4";
    let changed = sqlx::query(swap)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(version)
        .bind(&original)
        .bind(&replacement)
        .execute(&f.owner)
        .await?;
    assert_eq!(changed.rows_affected(), 1);
    let empty = query("absentneedle", None);
    let denied = search::search(&f.pool, &reader, &empty).await;
    let restored = sqlx::query(swap)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(version)
        .bind(&replacement)
        .bind(&original)
        .execute(&f.owner)
        .await?;
    assert_eq!(restored.rows_affected(), 1);
    assert!(
        denied.is_err(),
        "empty search released under a substituted policy"
    );
    let allowed = search::search(&f.pool, &reader, &empty).await?;
    assert_eq!(allowed.coverage, "complete");
    assert_eq!(allowed.total, 0);
    assert!(allowed.hits.is_empty());
    assert_eq!(search::search(&f.pool, &reader, &request).await?.total, 3);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn comparison_index_reset_redelivers_the_original_accepted_prefix() -> Result<()> {
    let f = Fixture::new(true, 3).await?;
    let who = f.reader("reader");
    let request = query("finding", None);
    let initial = search::search(&f.pool, &who, &request).await?;
    assert_eq!(initial.coverage, "complete");
    assert_eq!(initial.total, 3);
    crate::pg_fixture::interrupt_epoch(&f.pool,f.run).await?;
    let cursor = query("finding", initial.next_cursor);
    assert!(search::search(&f.pool, &who, &cursor).await.is_err());
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let projector = tokio::spawn(search::run_projector(f.pool.clone(), stop));
    let coverage = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page = search::search(&f.pool, &who, &request).await?;
            if page.coverage == "complete" {
                return Ok::<_, anyhow::Error>(page);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    shutdown.send(true)?;
    projector.await?;
    let rebuilt = coverage.context("comparison index did not catch up")??;
    assert_eq!(rebuilt.total, initial.total);
    assert_eq!(rebuilt.hits[0].sources, initial.hits[0].sources);
    assert!(rebuilt.next_cursor.is_some());
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_search_rebuilds_an_empty_index_and_rechecks_revoked_sources() -> Result<()> {
    use db::{
        review_storage::{accepted_list::ListRequest, recovery::cold::Owner},
        session_store::Execution,
    };
    let mut f = Fixture::unprojected(true, 3).await?;
    let who = f.reader("cold-reader");
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    sqlx::query("UPDATE review_storage_admission SET search_enabled=1,revision=1")
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    session_store::flush_execution(&f.pool).await?;
    let digest: String =
        sqlx::query_scalar("SELECT import_sha256 FROM public.session_stores WHERE store_id=$1")
            .bind(&f.store)
            .fetch_one(&f.owner)
            .await?;
    anyhow::ensure!(digest==db::evidence_spool::sha256_hex(format!("forge-postgresql-execution-v1:{}",f.store).as_bytes()));
    let identity=Owner::fresh(f.store.parse()?)?;
    let objects = f._dir.path().canonicalize()?.join("independent");
    Execution::verify_startup(&f.pool).await?;
    f.writer.shutdown().await;
    f.pool.close().await;
    f.owner.close().await;
    f.owner = sqlx::postgres::PgPoolOptions::new().max_connections(5)
        .connect_with((*f.index.connect_options()).clone().options([("chainworks.store_id",f.store.as_str())]))
        .await?;
    let native = Execution::open(f.owner.clone(), &identity, &objects).await?;
    let request = query("finding", None);
    for denied in [-1, 0, 2] {
        assert!(native.search(&who, &request, denied).await.is_err());
    }
    let pending = native.pending_search_events().await?;
    assert_eq!(pending.len(), 3);
    native.project_search(pending[2]).await?;
    assert_eq!(native.search_checkpoint().await?, 0);
    for event in &pending[..2] {
        native.project_search(*event).await?;
    }
    assert_eq!(native.search_checkpoint().await?, pending[2]);
    assert!(native.pending_search_events().await?.is_empty());
    let first = native.search(&who, &request, 1).await?;
    assert_eq!(first.total, 3);
    let cursor = query(
        "finding",
        Some(first.next_cursor.context("missing cursor")?),
    );
    assert_eq!(native.search(&who, &cursor, 1).await?.total, 3);
    let list = ListRequest {
        limit: 5,
        ..Default::default()
    };
    assert!(native.accepted_list(&who, &list).await?.items.is_empty());
    let current = native.authorize(&who, &[]).await?.policy_version;
    let denial = [PolicyRule {
        recipient: who.clone(),
        source_name: "proposal_review_cursor_1".into(),
        allowed: false,
    }];
    native.configure(f.run, current, &denial).await?;
    drop(native);
    let reopened = Execution::open(f.owner.clone(), &identity, &objects).await?;
    assert!(reopened.search(&who, &cursor, 1).await.is_err());
    let page = reopened.search(&who, &request, 1).await?;
    assert_eq!(page.total, 2);
    assert!(page
        .hits
        .iter()
        .flat_map(|hit| &hit.sources)
        .all(|s| s.name != "proposal_review_cursor_1"));
    f.owner.close().await;
    assert!(reopened.accepted_list(&who, &list).await.is_err());
    assert!(reopened.search(&who, &request, 1).await.is_err());
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn public_search_requires_an_exact_enabled_owner_grant() -> Result<()> {
    let f = Fixture::new(true, 3).await?;
    let who = f.reader("reader");
    let request = query("finding", None);
    let count = "SELECT COUNT(*) FROM public.publication_guards
                 WHERE store_id=$1 AND relation='review_storage_admission'";
    assert_eq!(
        sqlx::query_scalar::<_, i64>(count)
            .bind(&f.store)
            .fetch_one(&f.owner)
            .await?,
        0
    );
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    sqlx::query("UPDATE review_storage_admission SET search_enabled=1,revision=1")
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    // Exhaust the control pool before even the first route and policy lookup.
    // No part of a bound PostgreSQL search, including release, may check it out.
    let held = f.hold_local().await?;
    let page = tokio::time::timeout(
        PROJECT_DEADLINE,
        search::search_with_admission(&f.pool, &who, &request, 1),
    )
    .await
    .context("bound search checked out a local connection")??;
    assert!(tokio::time::timeout(
        PROJECT_DEADLINE,
        search::latest_snapshot_metadata(&f.pool, f.run)
    )
    .await
    .context("metadata checked out a local connection")??
    .is_some());
    assert_eq!(page.total, 3);
    let cursor = query("finding", page.next_cursor);
    let grant: String = sqlx::query_scalar(
        "DELETE FROM public.publication_guards WHERE store_id=$1
         AND relation='review_storage_admission' AND identity='1' RETURNING facts::text",
    )
    .bind(&f.store)
    .fetch_one(&f.owner)
    .await?;
    for q in [&request, &cursor] {
        let error = search::search_with_admission(&f.pool, &who, q, 1)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "search_quality_proof_required");
    }
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
         VALUES ($1,'review_storage_admission','1',$2::jsonb)",
    )
    .bind(&f.store)
    .bind(grant)
    .execute(&f.owner)
    .await?;
    // A compact row cannot override a missing or revoked full decision.
    let set = "UPDATE public.publication_guards
               SET facts=jsonb_set(facts,'{search_enabled}',to_jsonb($2::bigint))
               WHERE store_id=$1 AND relation='control_review_storage_admission' AND identity='1'";
    assert_eq!(sqlx::query(set).bind(&f.store).bind(0_i64)
        .execute(&f.owner).await?.rows_affected(), 1);
    for q in [&request, &cursor] {
        let result = search::search_with_admission(&f.pool, &who, q, 1).await;
        assert!(result.is_err(), "compact grant survived a disabled decision");
        assert_eq!(result.unwrap_err().to_string(), "search_quality_proof_required");
    }
    sqlx::query(set).bind(&f.store).bind(1_i64).execute(&f.owner).await?;
    let resumed = tokio::time::timeout(
        PROJECT_DEADLINE,
        search::search_with_admission(&f.pool, &who, &cursor, 1),
    )
    .await
    .context("bound continuation checked out a local connection")??;
    drop(held);
    assert_eq!(resumed.total, 3);
    assert_ne!(resumed.hits[0].segment_id, page.hits[0].segment_id);
    f.finish().await
}

#[path = "support/accepted_list_owner.rs"]
mod accepted_list_owner;

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_search_authorizes_producer_admissions_and_inherited_retry_denials() -> Result<()> {
    use domain::ids::AgentExecutionId;
    use domain::review_context::SourceReference;
    let mut f = Fixture::new(true, 1).await?;
    let stage: String = sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=$1")
        .bind(f.run.to_string())
        .fetch_one(&f.pool)
        .await?;
    let producer = AgentExecutionId::new().to_string();
    let failed = AgentExecutionId::new().to_string();
    let retry = AgentExecutionId::new().to_string();
    let agent = |id: &str, role: &str| Recipient::Agent {
        run_id: f.run,
        stage_execution_id: stage.clone(),
        role_id: role.into(),
        agent_execution_id: id.into(),
    };
    let reader = agent(&retry, "reader");
    let predecessor = agent(&failed, "reader");
    let source = SourceReference {
        run_id: f.run,
        name: "proposal_review_cursor_0".into(),
        producing_generation: 1,
        source_sha256: db::evidence_spool::sha256_hex(b"finding privatebody 0"),
    };
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    for (id, role, status) in [
        (&producer, "reviewer", "running"),
        (&failed, "reader", "failed"),
        (&retry, "reader", "running"),
    ] {
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                     VALUES($1,$2,$2,$3,'fixture',$4,'now')")
            .bind(id).bind(&stage).bind(role).bind(status).execute(&mut **tx).await?;
    }
    sqlx::query("UPDATE runs SET current_state='review',status='running' WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&mut **tx)
        .await?;
    let payload = serde_json::json!({
        "task_name":"review","agent_id":"reviewer","stage_execution_id":stage,
        "task_inputs": [],"task_outputs":["proposal_review_followup"],
        "declared_outputs":[{"output_name":"proposal_review_followup"}],
        "workflow_output_generation":1,"workflow_output_execution":producer,
        "run_id":f.run,"stage_id":"review","workflow_data_plane":"forge_api_v1",
        "p058_claimed":{"agent_execution_id":producer,"artifact_claim_key":{
            "run_id":f.run,"stage_execution_id":stage,"owner_kind":"stage_execution",
            "owner_id":stage,"agent_execution_id":producer,"source_work_item_id":producer
        }}
    });
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at)
                VALUES($1,'invoke_agent',$2,'running',$3,'review',1,'now','now')")
        .bind(&producer).bind(payload.to_string()).bind(f.run.to_string()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims
                 (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
                 VALUES($1,$2,$2,$3,$3,'now','now')")
        .bind(f.run.to_string()).bind(&stage).bind(&producer).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at)
                 VALUES($1,$2,$3,0,$4,'now')")
        .bind(uuid::Uuid::new_v4().to_string()).bind(f.run.to_string())
        .bind(serde_json::to_string(&agent(&producer,"reviewer"))?)
        .bind(serde_json::to_string(&[access::SourceProvenance::from(source.clone())])?)
        .execute(&mut **tx).await?;
    tx.commit().await?;
    // No declared edge or source in the text. The producer's previously
    // delivered assignment is the only link to the revoked source.
    outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: f.run,
            stage_execution_id: &stage,
            agent_execution_id: Some(&producer),
            expected_generation: 1,
            idempotency_key: "admitted-output",
            inputs: &[],
            outputs: &BTreeMap::from([(
                "proposal_review_followup".into(),
                "hiddenadmission".into(),
            )]),
        },
    )
    .await?;
    assert_eq!(search::project_event(&f.pool, 2).await?, 2);
    let request = query("hiddenadmission", None);
    let held = f.hold_local().await?;
    let visible =
        tokio::time::timeout(PROJECT_DEADLINE, search::search(&f.pool, &reader, &request))
            .await??;
    drop(held);
    assert_eq!(visible.total, 1);
    let deny = PolicyRule {
        recipient: predecessor,
        source_name: source.name.clone(),
        allowed: false,
    };
    access::configure(&f.pool, f.run, 0, std::slice::from_ref(&deny)).await?;
    f.reopen().await?;
    let held = f.hold_local().await?;
    let denied = tokio::time::timeout(PROJECT_DEADLINE, search::search(&f.pool, &reader, &request))
        .await??;
    drop(held);
    assert!(denied.hits.is_empty() && denied.total == 0 && denied.next_cursor.is_none());
    let grant = PolicyRule {
        recipient: reader.clone(),
        source_name: source.name,
        allowed: true,
    };
    access::configure(&f.pool, f.run, 1, &[deny, grant]).await?;
    assert_eq!(search::search(&f.pool, &reader, &request).await?.total, 1);
    // A valid but substituted read set could otherwise pass every policy
    // rule and supply a different graph from the one accepted at commit.
    let change = "UPDATE public.workflow_output_generations SET inputs_json=$3
                WHERE store_id=$1 AND run_id=$2 AND generation=2 AND inputs_json=$4";
    let replacement = r#"["proposal_review_cursor_0"]"#;
    let changed = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(replacement)
        .bind("[]")
        .execute(&f.owner)
        .await?;
    assert_eq!(changed.rows_affected(), 1);
    let result = search::search(&f.pool, &reader, &request).await;
    let restored = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind("[]")
        .bind(replacement)
        .execute(&f.owner)
        .await?;
    assert_eq!(restored.rows_affected(), 1);
    assert_eq!(result?.total, 0);
    assert_eq!(search::search(&f.pool, &reader, &request).await?.total, 1);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_references_and_recipient_graph_require_the_exact_owner_prefix() -> Result<()> {
    use access::{AccessError, SourceProvenance};
    let mut f = Fixture::new(true, 2).await?;
    let reader = f.reader("reference-reader");
    let name = "proposal_review_cursor_0";
    let uri = format!("chainworks://runs/{}/workflow-outputs/1/{name}", f.run);
    let stale = format!("chainworks://runs/{}/workflow-outputs/2/{name}", f.run);
    let idea: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1")
        .bind(f.run.to_string())
        .fetch_one(&f.pool)
        .await?;
    let seed = SourceProvenance::IdeaSeed {
        run_id: f.run,
        idea_id: idea.parse()?,
    };
    let held = f.hold_local().await?;
    let (source, receipt) = tokio::time::timeout(PROJECT_DEADLINE, async {
        let source = access::workflow_reference_at(&f.pool, f.run, name, 2).await?;
        assert_eq!(source.producing_generation, 1);
        assert_eq!(
            access::workflow_reference_for_uri(&f.pool, f.run, &uri).await?,
            source
        );
        assert!(access::workflow_reference_for_uri(&f.pool, f.run, &stale)
            .await
            .is_err());
        assert!(access::workflow_reference_at(&f.pool, f.run, name, 3)
            .await
            .is_err());
        let refs = std::slice::from_ref(&source);
        let receipt = access::authorize(&f.pool, &reader, refs).await?;
        assert_eq!(
            receipt.sources,
            vec![SourceProvenance::from(source.clone())]
        );
        let mut roots = receipt.sources.clone();
        roots.push(seed.clone());
        assert_eq!(
            access::authorize_sources(&f.pool, &reader, &roots)
                .await?
                .sources,
            roots
        );
        roots[1] = SourceProvenance::IdeaSeed {
            run_id: f.run,
            idea_id: IdeaId::new(),
        };
        assert!(access::authorize_sources(&f.pool, &reader, &roots)
            .await
            .is_err());
        assert_eq!(
            access::admit_release(&f.pool, &reader, refs, Some(&receipt)).await?,
            receipt
        );
        Ok::<_, anyhow::Error>((source, receipt))
    })
    .await
    .context("bound references or preflight checked out SQLite")??;
    drop(held);

    f.owner.close().await;
    assert!(access::workflow_reference_for_uri(&f.pool, f.run, &uri)
        .await
        .is_err());
    assert!(access::authorize(&f.pool, &reader, &[]).await.is_err());
    f.reopen().await?;
    access::configure(
        &f.pool,
        f.run,
        0,
        &[
            PolicyRule {
                recipient: reader.clone(),
                source_name: name.into(),
                allowed: false,
            },
            PolicyRule {
                recipient: reader.clone(),
                source_name: "idea".into(),
                allowed: false,
            },
        ],
    )
    .await?;
    f.reopen().await?;
    let held = f.hold_local().await?;
    tokio::time::timeout(PROJECT_DEADLINE, async {
        let refs = std::slice::from_ref(&source);
        assert_eq!(
            access::workflow_reference_for_uri(&f.pool, f.run, &uri).await?,
            source
        );
        let denied = access::authorize(&f.pool, &reader, refs).await.unwrap_err();
        assert!(matches!(
            denied.downcast_ref::<AccessError>(),
            Some(AccessError::NotFound)
        ));
        assert!(access::authorize_sources(&f.pool, &reader, &[seed])
            .await
            .is_err());
        assert!(
            access::admit_release(&f.pool, &reader, refs, Some(&receipt))
                .await
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("bound revocation checked out SQLite")??;
    drop(held);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_file_mirror_and_legacy_receipts_recheck_drift_and_revocation() -> Result<()> {
    use access::{AccessError, SourceProvenance};
    let mut f = Fixture::new(true, 1).await?;
    let reader = f.reader("preview");
    let name = "proposal_review_cursor_0";
    let digest = db::evidence_spool::sha256_hex(b"finding privatebody 0");
    let artifact = uuid::Uuid::new_v4().to_string();
    let legacy = uuid::Uuid::new_v4().to_string();
    let generation = uuid::Uuid::new_v4().to_string();
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    for (id, label) in [(&artifact, name), (&legacy, "legacy-note")] {
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,provider,created_at,is_pinned)
            VALUES($1,$2,'review','lead',$3,'note','text',$4,$5,'fixture','now',0)")
            .bind(id).bind(f.run.to_string()).bind(label).bind(label).bind(&digest).execute(&mut **tx).await?;
    }
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,
        canonical_path,raw_path,raw_status,canonical_status,source_stage_execution_id,source_generation_verified,
        valid,created_at) SELECT $1,$2,$3,'note','unused','unused','implemented','valid',id,1,1,'now'
        FROM stage_executions WHERE run_id=$2")
        .bind(&generation).bind(f.run.to_string()).bind(&artifact).execute(&mut **tx).await?;
    tx.commit().await?;
    let held = f.hold_local().await?;
    let (file,old)=tokio::time::timeout(PROJECT_DEADLINE,async {
        assert!(access::legacy_artifact_access_allowed(&f.pool,f.run).await?);
        let file=access::artifact_preview_source(&f.pool,f.run,&artifact,name,Some(&digest)).await?;
        assert!(matches!(&file,SourceProvenance::FileGeneration{generation_id,..} if generation_id==&generation));
        let raw=access::artifact_preview_source(&f.pool,f.run,&legacy,"legacy-note",Some(&digest)).await?;
        assert!(matches!(&raw,SourceProvenance::LegacyArtifact{artifact_id,..} if artifact_id==&legacy));
        let mut receipts=Vec::new();
        for root in [&file,&raw] {
            let roots=std::slice::from_ref(root);
            let receipt=access::authorize_sources(&f.pool,&reader,roots).await?;
            assert_eq!(access::admit_source_release(&f.pool,&reader,roots,Some(&receipt)).await?,receipt);
            receipts.push(receipt);
        }
        Ok::<_,anyhow::Error>((file,receipts))
    }).await.context("file receipt waited for SQLite")??;
    drop(held);

    // Keep the link and local projection intact, alter only the native bytes'
    // recorded digest. An old receipt must not make drift acceptable.
    let change = "UPDATE public.workflow_output_versions SET sha256=$4
                 WHERE store_id=$1 AND run_id=$2 AND generation=1 AND name=$3 AND sha256=$5";
    let substituted = "0".repeat(64);
    let changed = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(name)
        .bind(&substituted)
        .bind(&digest)
        .execute(&f.owner)
        .await?;
    assert_eq!(changed.rows_affected(), 1);
    let bad = access::admit_source_release(&f.pool, &reader, &old[0].sources, Some(&old[0])).await;
    let restored = sqlx::query(change)
        .bind(&f.store)
        .bind(f.run.to_string())
        .bind(name)
        .bind(&digest)
        .bind(&substituted)
        .execute(&f.owner)
        .await?;
    assert_eq!(restored.rows_affected(), 1);
    assert!(bad.is_err());

    let mut rule = PolicyRule {
        recipient: reader.clone(),
        source_name: name.into(),
        allowed: true,
    };
    access::configure(&f.pool, f.run, 0, std::slice::from_ref(&rule)).await?;
    assert!(!access::legacy_artifact_access_allowed(&f.pool, f.run).await?);
    assert!(
        access::admit_source_release(&f.pool, &reader, &old[1].sources, Some(&old[1]))
            .await
            .is_err()
    );
    let stale = access::admit_source_release(&f.pool, &reader, &old[0].sources, Some(&old[0]))
        .await
        .unwrap_err();
    assert!(matches!(
        stale.downcast_ref::<AccessError>(),
        Some(AccessError::StaleAuthorization)
    ));
    let fresh = access::admit_source_release(&f.pool, &reader, &[file], None).await?;
    assert_eq!(fresh.policy_version, 1);
    rule.allowed = false;
    access::configure(&f.pool, f.run, 1, &[rule]).await?;
    f.reopen().await?;
    let held = f.hold_local().await?;
    tokio::time::timeout(PROJECT_DEADLINE, async {
        assert!(
            access::admit_source_release(&f.pool, &reader, &fresh.sources, Some(&fresh))
                .await
                .is_err()
        );
        assert!(access::authorize_sources(&f.pool, &reader, &fresh.sources)
            .await
            .is_err());
        assert!(access::artifact_preview_source(
            &f.pool,
            f.run,
            &legacy,
            "legacy-note",
            Some(&digest)
        )
        .await
        .is_err());
    })
    .await
    .context("file revocation waited for SQLite")?;
    drop(held);
    f.finish().await
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
