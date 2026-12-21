//! Bound search projection. The cursor and event log belong to the same
//! PostgreSQL namespace as the applied index. Never advance through a gap.
use super::{bounded, owner_segments, owner_suffix, SearchIndex};
use crate::{
    review_storage::{self as storage, StorageError},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use sqlx::{PgConnection, PgPool};

pub(super) fn database(store: &Store) -> Result<&str> {
    Ok(&store.id)
}

pub(crate) async fn checkpoint(store: &Store) -> Result<i64> {
    bounded(
        sqlx::query_scalar(
            "SELECT COALESCE(c.checkpoint,0)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN public.review_storage_projection_cursors_v1 c ON c.database_id=$3
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4
           AND current_setting('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(database(store)?)
        .bind(store.execution_confirmed())
        .fetch_one(&store.pg),
    )
    .await
}

pub(crate) async fn pending(store: &Store) -> Result<Vec<i64>> {
    // Limit only after eligibility and per-run ranking, so one broken
    // dependency cannot occupy all eight projector tasks.
    bounded(sqlx::query_scalar(
        "WITH pending AS (
           SELECT a.event_id,row_number() OVER (PARTITION BY a.run_id ORDER BY a.event_id) AS turn
           FROM public.publication_acceptances a
           JOIN public.session_stores s USING(store_id)
           JOIN public.execution_frontiers f USING(store_id)
           JOIN public.publication_guards r ON r.store_id=a.store_id
             AND r.relation='review_storage_routes' AND r.identity=a.run_id
           LEFT JOIN public.review_storage_projection_events_v1 e ON e.database_id=$3 AND e.event_id=a.event_id
           WHERE a.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4
             AND current_setting('synchronous_commit')='on'
             AND a.event_id > COALESCE((SELECT checkpoint FROM public.review_storage_projection_cursors_v1
                                         WHERE database_id=$3),0)
             AND r.facts->>'state'='active' AND e.event_id IS NULL)
         SELECT event_id FROM pending WHERE turn<=4 ORDER BY turn,event_id LIMIT 64"
    ).bind(&store.id).bind(&store.digest).bind(database(store)?)
      .bind(store.execution_confirmed()).fetch_all(&store.pg)).await
}

/// Serialize with projection publication and page retention under the
/// existing management fence. Keep receipts above an unrelated earlier gap.
pub(super) async fn rewind_held(
    tx: &mut PgConnection,
    store: &Store,
    runs: &[RunId],
) -> Result<()> {
    let database = database(store)?;
    let ids = runs.iter().map(ToString::to_string).collect::<Vec<_>>();
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext($1)::bigint),
                        pg_advisory_xact_lock(hashtextextended($1,7732191))",
    )
    .bind(database)
    .execute(&mut *tx)
    .await?;
    let frozen = sqlx::query(
            "SELECT identity FROM public.publication_guards
             WHERE store_id=$1 AND relation='review_storage_routes' AND identity=ANY($2)
               AND facts->>'run_id'=identity AND facts->>'state'='held' AND facts->>'backend'='postgresql_v1'
             FOR SHARE",
        )
        .bind(&store.id)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    ensure!(frozen.len() == ids.len(), StorageError::RouteChanged);
    // Keep receipts for other runs, including those beyond the new gap.
    // A pre-existing earlier gap must never advance during a reset.
    sqlx::query(
        "WITH affected AS (
               SELECT event_id FROM public.publication_acceptances
               WHERE store_id=$1 AND run_id=ANY($2)
             ), removed AS (
               DELETE FROM public.review_storage_projection_events_v1
               WHERE database_id=$3 AND event_id IN (SELECT event_id FROM affected)
             ), gap AS (SELECT MIN(event_id) AS first_id FROM affected)
             UPDATE public.review_storage_projection_cursors_v1 c
             SET checkpoint=COALESCE((SELECT MAX(a.event_id) FROM public.publication_acceptances a
                                      WHERE a.store_id=$1 AND a.event_id<gap.first_id),0)
             FROM gap WHERE c.database_id=$3 AND c.checkpoint>=gap.first_id",
    )
    .bind(&store.id)
    .bind(&ids)
    .bind(database)
    .execute(&mut *tx)
    .await?;
    for statement in [
        "DELETE FROM public.review_storage_search_segments WHERE store_id=$1 AND run_id=ANY($2)",
        "DELETE FROM public.review_storage_search_applied WHERE store_id=$1 AND run_id=ANY($2)",
        "DELETE FROM public.review_storage_search_snapshots WHERE store_id=$1 AND run_id=ANY($2)",
    ] {
        sqlx::query(statement)
            .bind(database)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

pub(super) struct Fence<'a> {
    store: &'a Store,
    event: i64,
    candidate: String,
    epoch: i64,
    backend: &'static str,
}

impl Fence<'_> {
    pub(super) fn matches(&self, route: &storage::Route, database_id: &str) -> Result<()> {
        ensure!(
            route.epoch == self.epoch
                && route.backend == self.backend
                && database(self.store)? == database_id,
            StorageError::RouteChanged
        );
        Ok(())
    }

    /// Validate again inside the index transaction, after the stream lock.
    /// A concurrent route reset either follows this commit or invalidates it.
    pub(super) async fn verify(
        &self,
        conn: &mut PgConnection,
        run: RunId,
        generation: i64,
    ) -> Result<()> {
        self.store.lock_pg(conn).await?;
        sqlx::query(
            "SELECT a.event_id FROM public.publication_acceptances a
             JOIN public.publication_guards r ON r.store_id=a.store_id
               AND r.relation='review_storage_routes' AND r.identity=a.run_id
             JOIN public.publication_candidates c ON c.store_id=a.store_id AND c.candidate_id=a.candidate_id
               AND c.run_id=a.run_id AND c.state='accepted' AND c.manifest_hash=a.manifest_hash
             WHERE a.store_id=$1 AND a.event_id=$2 AND a.run_id=$3 AND a.generation=$4
               AND a.candidate_id=$5 AND (r.facts->>'epoch')::bigint=$6
               AND r.facts->>'run_id'=a.run_id AND r.facts->>'state'='active'
               AND r.facts->>'backend'=$7
               AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                   WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
             FOR SHARE OF r,c,a"
        ).bind(&self.store.id).bind(self.event).bind(run.to_string()).bind(generation)
          .bind(&self.candidate).bind(self.epoch).bind(self.backend).fetch_optional(conn).await?
          .ok_or(StorageError::RouteChanged)?;
        Ok(())
    }
}

pub(super) async fn project<'a>(
    store: &'a Store,
    event: i64,
    load_index: impl FnOnce() -> Result<PgPool>,
) -> Result<i64> {
    let (run, generation, candidate, epoch, backend): (String, i64, String, i64, String) = {
        let _admission = store.publication_read().await;
        // An older control adapter may still owe a prefix. Its own worker
        // delivers it. The indexer never acquires the local writer or pool.
        native::require_confirmed(store)?;
        bounded(sqlx::query_as(
            "SELECT a.run_id,a.generation,a.candidate_id,(r.facts->>'epoch')::bigint,r.facts->>'backend'
             FROM public.publication_acceptances a JOIN public.session_stores s USING(store_id)
             JOIN public.execution_frontiers f USING(store_id)
             JOIN public.publication_guards r ON r.store_id=a.store_id
               AND r.relation='review_storage_routes' AND r.identity=a.run_id
             WHERE a.store_id=$1 AND s.import_sha256=$2 AND a.event_id=$3 AND f.applied_seq>=$4
               AND current_setting('synchronous_commit')='on'
               AND r.facts->>'run_id'=a.run_id AND r.facts->>'state'='active'
               AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                   WHERE q.store_id=$1 AND q.relation='review_source_quarantine')"
        ).bind(&store.id).bind(&store.digest).bind(event).bind(store.execution_confirmed())
          .fetch_one(&store.pg)).await?
    };
    ensure!(
        backend == storage::POSTGRES_BACKEND,
        StorageError::Integrity
    );
    let run: RunId = run.parse()?;
    let pg = load_index()?;
    let database = database(store)?;
    let (basis, ids) = owner_suffix(store, &pg, database).await?;
    let segments = tokio::time::timeout(
        storage::REMOTE_DEADLINE,
        owner_segments::build(store, &pg, run, generation, &candidate),
    )
    .await
    .map_err(|_| StorageError::Unavailable)??;
    let fence = Fence {
        store,
        event,
        candidate,
        epoch,
        backend: storage::POSTGRES_BACKEND,
    };
    let index = SearchIndex::Postgresql(pg);
    let event = Some((database.to_owned(), event, basis, ids));
    let checkpoint = index
        .install(run, generation, &segments, event, Some(fence))
        .await?;
    Ok(checkpoint)
}

pub(crate) async fn project_owned(store: &Store, event: i64) -> Result<i64> {
    project(store, event, || Ok(store.pg.clone())).await
}
