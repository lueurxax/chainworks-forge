//! All source lookups in an accepted list share a single repeatable-read
//! snapshot. Drop the entire page, including its inputs, on every retry.
use super::*;

pub(crate) struct PageSources<'a> {
    connection: &'a mut PgConnection,
    store: &'a Store,
    frontier: i64,
    recipient: &'a Recipient,
    cache: PageEdges,
}

impl<'a> PageSources<'a> {
    pub(crate) fn new(
        tx: &'a mut sqlx::Transaction<'_, sqlx::Postgres>,
        store: &'a Store,
        frontier: i64,
        recipient: &'a Recipient,
    ) -> Self {
        Self {
            connection: tx,
            store,
            frontier,
            recipient,
            cache: PageEdges::default(),
        }
    }

    pub(crate) fn connection(&mut self) -> &mut PgConnection {
        self.connection
    }

    pub(crate) async fn check(&mut self, roots: &[SourceReference]) -> Result<SearchGraph> {
        let inputs = roots.iter().cloned().map(Into::into).collect::<Vec<_>>();
        let result = source_graph_inner(
            self.connection,
            self.store,
            self.frontier,
            self.recipient,
            &inputs,
            Some(&mut self.cache),
        )
        .await;
        if result.is_err() {
            self.cache = PageEdges::default();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        repos::workflow_outputs::{self as outputs, CommitOutputs},
        session_store,
    };
    use domain::ids::{IdeaId, StageExecutionId};
    use sqlx::PgPool;
    use std::collections::BTreeMap;

    // While the first release statement waits for the current transition,
    // a second write queues for the same run. A retry in a fresh but still
    // unprotected snapshot collides again and loses the entire search page.
    async fn two_transitions(
        pool: &sqlx::PgPool,
        store: &Store,
        run: RunId,
    ) -> Result<()> {
        use crate::review_storage::search::{search, SearchRequest};
        use tokio::time::{timeout, Duration};
        let permit = session_store::progress::transition_permit(store, run).await?;
        let mut first = store.pg.begin().await?;
        let mut next = store.pg.begin().await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *first).await?;
        let next_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *next).await?;
        const TRANSITION: &str = "UPDATE public.publication_guards SET facts=facts
            WHERE store_id=$1 AND relation='runs' AND identity=$2";
        assert_eq!(sqlx::query(TRANSITION).bind(&store.id).bind(run.to_string())
            .execute(&mut *first).await?.rows_affected(), 1);
        let db = pool.clone();
        let task = tokio::spawn(async move {
            search(&db, &Recipient::Principal { run_id: run, principal_id: "reader".into() },
                &SearchRequest { query: "evidence".into(), language: "en".into(),
                    review_pass_id: None, limit: 1, cursor: None }).await
        });
        let wait_for_page = |blocker: i32| async move {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                 WHERE $1=ANY(pg_blocking_pids(pid)) AND query LIKE '%review_storage_admission%')")
                .bind(blocker).fetch_one(&store.pg).await? {
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(1), wait_for_page(pid)).await??;
        let key = store.id.clone();
        let second = tokio::spawn(async move {
            sqlx::query(TRANSITION).bind(key).bind(run.to_string()).execute(&mut *next).await?;
            Ok::<_, anyhow::Error>(next)
        });
        timeout(Duration::from_secs(1), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT cardinality(pg_blocking_pids($1)) > 0")
                .bind(next_pid).fetch_one(&store.pg).await? {
                tokio::task::yield_now().await;
            }
            Ok::<_, anyhow::Error>(())
        }).await??;
        first.commit().await?;
        let next = second.await??;
        let collided = timeout(Duration::from_millis(150), wait_for_page(next_pid)).await;
        next.commit().await?;
        drop(permit);
        let result = task.await?;
        assert!(collided.is_err(), "retry raced the next transition: {:?}", result.as_ref().err());
        result?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn visible_union_reuses_exact_nodes_only_in_the_current_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open(&format!(
            "{}",
            dir.path().join("test.db").display()
        ))
        .await?;
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer.clone()).await?;
        crate::review_storage::install_backend(&pool, pg.clone()).await?;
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
        crate::pg_fixture::require_route(&pool, run, 1, crate::review_storage::POSTGRES_BACKEND)
            .await?;
        let mut sources = Vec::new();
        for n in 0..2 {
            let name = format!("proposal_review_cursor_{n}");
            let value = format!("exact evidence {n}");
            let values = BTreeMap::from([(name.clone(), value.clone())]);
            let expected_generation = outputs::current_generation(&pool, run).await?;
            outputs::commit(
                &pool,
                &CommitOutputs {
                    run_id: run,
                    stage_execution_id: &stage,
                    agent_execution_id: None,
                    expected_generation,
                    idempotency_key: &name,
                    inputs: &[],
                    outputs: &values,
                },
            )
            .await?;
            sources.push(SourceReference {
                run_id: run,
                name,
                producing_generation: n + 1,
                source_sha256: crate::evidence_spool::sha256_hex(value.as_bytes()),
            });
        }
        let recipient = Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        };
        let store = session_store::get(&pool).unwrap();
        let mut first = ReleaseAttempt::begin(&store, true).await?;
        let reference =
            search_graph(&mut first.tx, &store, first.frontier, &recipient, &sources).await?;
        let mut page = PageSources::new(&mut first.tx, &store, first.frontier, &recipient);
        page.check(&sources[..1]).await?;
        page.check(&sources[1..]).await?;
        let before = page.cache.hits;
        assert!(reference == page.check(&sources).await?);
        assert!(
            page.cache.hits >= before + 2,
            "the final union re-read both immutable source rows"
        );
        let mut changed = sources.clone();
        changed[0].source_sha256 = "e".repeat(64);
        assert!(page.check(&changed).await.is_err());
        assert!(reference == page.check(&sources).await?);
        drop(page);
        first.tx.rollback().await?;
        drop(first.admission);
        two_transitions(&pool, &store, run).await?;
        // A hidden dependency excludes the entire segment, including a
        // previously visible sibling. The next group is independent.
        let groups: &[&[SourceReference]] = &[
            &sources[..1], &changed, &sources[1..], &changed[..1], &sources,
        ];
        let version = reference.receipt.policy_version;
        assert_eq!(
            visible_groups(&store, &recipient, groups, version).await?,
            [true, false, true, false, true],
        );
        assert_eq!(
            visible_groups(&store, &recipient, groups, version + 1).await
                .unwrap_err().to_string(),
            "search_snapshot_expired",
        );
        assert!(visible_groups(&store, &recipient, &[sources.as_slice(); 33], version)
            .await.is_err());
        sqlx::query("DELETE FROM public.workflow_output_versions WHERE store_id=$1 AND run_id=$2 AND generation=1")
            .bind(&store.id).bind(run.to_string()).execute(&pg).await?;
        assert_eq!(
            visible_groups(&store, &recipient, groups, version).await?,
            [false, false, true, false, false],
        );
        let mut second = ReleaseAttempt::begin(&store, true).await?;
        let mut fresh = PageSources::new(&mut second.tx, &store, second.frontier, &recipient);
        assert_eq!(fresh.cache.hits, 0);
        assert!(fresh.check(&sources).await.is_err());
        drop(fresh);
        second.tx.rollback().await?;
        drop(second.admission);
        writer.shutdown().await;
        pool.close().await;
        pg.close().await;
        Ok(())
    }
}
