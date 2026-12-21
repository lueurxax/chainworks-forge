//! Session and provider reads share one authenticated PostgreSQL snapshot.
//! A missing owner must never be reported as an empty result.
use super::{authority, flush, get, Store};
use crate::repos::provider_sessions::{
    IdentityHoldSummary, ProviderCancellationIntent, ProviderSession,
};
use anyhow::{ensure, Context, Result};
use domain::session::{SessionGeneration, SessionLineage};
use sqlx::{Postgres, PgPool, Transaction};
use std::sync::atomic::Ordering;

pub(crate) mod diagnostics;

pub(crate) struct Reader {
    tx: Transaction<'static, Postgres>,
    id: String,
}

pub(crate) enum Sessions<'a> {
    Id(&'a str),
    Run(&'a str),
    Ambiguous,
}

pub(crate) enum Cancellations<'a> {
    All(&'a str),
    LatestActive(&'a str),
    Unassigned,
}

pub(crate) enum Generations<'a> {
    Id(&'a str),
    Active(&'a str),
    All(&'a str),
}

impl Reader {
    pub(crate) async fn installed(pool: &PgPool) -> Result<Option<Self>> {
        let Some(store) = get(pool) else {
            return Ok(None);
        };
        // Flush the committed prefix before the snapshot. A concurrent
        // change can linearize after it, never before an earlier commit.
        flush(pool).await?;
        Ok(Some(Self::begin(&store).await?))
    }

    pub(super) async fn begin(store: &Store) -> Result<Self> {
        Self::begin_snapshot(store, None).await
    }

    async fn begin_snapshot(store: &Store, namespace_revision: Option<i64>) -> Result<Self> {
        ensure!(
            !store.failed.load(Ordering::Acquire),
            "session_store_restart_required"
        );
        // A control writer marks its outcome unknown while awaiting COMMIT.
        // Join that writer before reserving a connection. A lost reply still
        // fences this read once the writer has released its permit.
        authority::native::wait_confirmed(store).await?;
        let mut tx = crate::review_storage::bounded(
            store
                .pg
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY"),
        )
        .await?;
        crate::review_storage::bounded(
            sqlx::query(
                "SELECT pg_advisory_xact_lock_shared(hashtextextended(s.store_id,0)),
                    set_config('statement_timeout','2s',TRUE),
                    CASE WHEN $4::bigint IS NOT NULL THEN set_config('chainworks.store_id',s.store_id,true) END,
                    CASE WHEN $4::bigint IS NOT NULL THEN set_config('search_path','pg_catalog,forge',true) END
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $3
               AND ($4::bigint IS NULL OR (forge.revision()=$4 AND NOT pg_is_in_recovery()))
               AND current_setting('synchronous_commit')='on'
               AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                   WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')",
            )
            .bind(&store.id)
            .bind(&store.digest)
            .bind(store.execution_confirmed())
            .bind(namespace_revision)
            .fetch_one(&mut *tx),
        )
        .await
        .context("session_owner_unavailable")?;
        Ok(Self {
            tx,
            id: store.id.clone(),
        })
    }

    /// Continuation guards share the committed operator snapshot. They must
    /// be readable even when all ordinary repository connections are busy.
    /// The namespace is local to this read-only transaction on the owner pool.
    pub(crate) async fn continuation_snapshot(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
        let store = super::operator_owner(pool).await?.context("continuation_owner_required")?;
        let reader = Self::begin_snapshot(&store, Some(super::connection::REVISION))
            .await
            .context("continuation_owner_unavailable")?;
        Ok(reader.tx)
    }

    pub(crate) async fn sessions(mut self, filter: Sessions<'_>) -> Result<Vec<ProviderSession>> {
        let (id, run) = match filter {
            Sessions::Id(id) => (Some(id), None),
            Sessions::Run(run) => (None, Some(run)),
            Sessions::Ambiguous => (None, None),
        };
        let rows = sqlx::query_as(
            "SELECT provider_session_id,run_id,agent_execution_id,provider,lifecycle_state,
                    process_id,process_start_identity,process_fate,process_fate_updated_at,created_at,updated_at
             FROM public.provider_sessions WHERE store_id=$1 AND
               (provider_session_id=$2 OR run_id=$3 OR
                ($2 IS NULL AND $3 IS NULL AND process_fate='identity_ambiguous'))
             ORDER BY created_at,provider_session_id"
        ).bind(self.id).bind(id).bind(run).fetch_all(&mut *self.tx).await?;
        self.tx.commit().await?;
        Ok(rows)
    }

    pub(crate) async fn intents(
        mut self,
        filter: Cancellations<'_>,
    ) -> Result<Vec<ProviderCancellationIntent>> {
        let (id, active) = match filter {
            Cancellations::All(id) => (Some(id), false),
            Cancellations::LatestActive(id) => (Some(id), true),
            Cancellations::Unassigned => (None, false),
        };
        let rows = sqlx::query_as(
            "SELECT provider_session_id,cancellation_epoch,intent_state,reason,
                    requested_at_monotonic_ms,requested_at_wall_clock,baseline_sample_id,shutdown_epoch,
                    shutdown_epoch_assigned_at
             FROM public.provider_cancellation_intents WHERE store_id=$1
               AND ((provider_session_id=$2 AND (NOT $3 OR intent_state IN ('requested','shutdown_started')))
                  OR ($2 IS NULL AND intent_state='requested' AND shutdown_epoch IS NULL))
             ORDER BY provider_session_id, CASE WHEN $3 THEN cancellation_epoch END DESC, cancellation_epoch
             LIMIT CASE WHEN $3 THEN 1 END"
        ).bind(self.id).bind(id).bind(active).fetch_all(&mut *self.tx).await?;
        self.tx.commit().await?;
        Ok(rows)
    }

    pub(crate) async fn holds(mut self, run: &str) -> Result<Vec<IdentityHoldSummary>> {
        let rows=sqlx::query_as(
            "SELECT p.provider_session_id,p.provider,p.process_id,p.process_start_identity,
                    c.cancellation_epoch,c.reason AS held_reason,
                    (SELECT g.facts->>'receipt_id' FROM public.publication_guards g
                     WHERE g.store_id=p.store_id AND g.relation='control_shutdown_interrupted_receipts'
                       AND g.facts->>'provider_session_id'=p.provider_session_id
                     ORDER BY g.facts->>'created_at' DESC,g.identity DESC LIMIT 1) AS latest_receipt_id
             FROM public.provider_sessions p
             LEFT JOIN public.provider_cancellation_intents c ON c.store_id=p.store_id
               AND c.provider_session_id=p.provider_session_id AND c.intent_state='held'
             WHERE p.store_id=$1 AND p.run_id=$2 AND p.process_fate='identity_ambiguous'
             ORDER BY p.created_at,p.provider_session_id,c.cancellation_epoch"
        ).bind(self.id).bind(run).fetch_all(&mut *self.tx).await?;
        self.tx.commit().await?;
        Ok(rows)
    }

    pub(crate) async fn lineage(
        mut self,
        identity: &str,
        key: Option<&str>,
    ) -> Result<Option<SessionLineage>> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT (to_jsonb(l)-'store_id')::text FROM public.session_lineages l WHERE store_id=$1
               AND (($3 IS NULL AND id=$2) OR (run_id=$2 AND lineage_id=$3))
             ORDER BY created_at,id LIMIT 1",
        )
        .bind(self.id)
        .bind(identity)
        .bind(key)
        .fetch_optional(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(row.map(|text| serde_json::from_str(&text)).transpose()?)
    }

    pub(crate) async fn generations(
        mut self,
        filter: Generations<'_>,
    ) -> Result<Vec<SessionGeneration>> {
        let (id, lineage, active) = match filter {
            Generations::Id(id) => (Some(id), None, false),
            Generations::Active(id) => (None, Some(id), true),
            Generations::All(id) => (None, Some(id), false),
        };
        let rows: Vec<String>=sqlx::query_scalar(
            "SELECT (to_jsonb(g)-'store_id')::text FROM public.session_generations g WHERE store_id=$1
               AND (id=$2 OR (lineage_id=$3 AND (NOT $4 OR EXISTS
                   (SELECT 1 FROM public.session_lineages l WHERE l.store_id=g.store_id
                      AND l.id=g.lineage_id AND l.active_generation_id=g.id))))
             ORDER BY generation,id"
        ).bind(self.id).bind(id).bind(lineage).bind(active).fetch_all(&mut *self.tx).await?;
        self.tx.commit().await?;
        rows.into_iter()
            .map(|text| Ok(serde_json::from_str(&text)?))
            .collect()
    }

    pub(crate) async fn next(mut self, lineage: &str) -> Result<i64> {
        let row = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation),0)+1 FROM public.session_generations
             WHERE store_id=$1 AND lineage_id=$2",
        )
        .bind(self.id)
        .bind(lineage)
        .fetch_one(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn count(
        mut self,
        generation: &str,
        event: &str,
        agent: Option<&str>,
    ) -> Result<i64> {
        let row=sqlx::query_scalar("SELECT COUNT(*) FROM public.session_events WHERE store_id=$1
             AND generation_id=$2 AND event_type=$3
             AND ($4::text IS NULL OR details_json::jsonb->'agent_execution_id'=to_jsonb($4::text))")
            .bind(self.id).bind(generation).bind(event).bind(agent).fetch_one(&mut *self.tx).await?;
        self.tx.commit().await?;
        Ok(row)
    }

    pub(crate) async fn live(mut self) -> Result<std::collections::HashSet<String>> {
        let rows = sqlx::query_scalar(
            "SELECT active_generation_id FROM public.session_lineages
             WHERE store_id=$1 AND active_generation_id IS NOT NULL AND closed_at IS NULL",
        )
        .bind(self.id)
        .fetch_all(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(rows.into_iter().collect())
    }
}
