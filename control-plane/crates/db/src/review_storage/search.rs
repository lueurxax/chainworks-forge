//! Accepted-only search. The policy boundary is deliberately ahead of text
//! loading, matching, rank, counts and pagination. Indexes are disposable.
use crate::{
    evidence_spool::sha256_hex,
    repos::review_source_access::Recipient,
};
use anyhow::{anyhow, ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

pub mod admission;
pub(crate) mod owner;
mod owner_segments;
mod snapshots;
pub(super) use owner::checkpoint as owner_checkpoint;
pub use snapshots::latest_snapshot_metadata;

const INDEX_VERSION: &str = "review_storage_v1";
const TTL_MS: i64 = 600_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    pub query: String,
    pub language: String,
    pub review_pass_id: Option<String>,
    pub limit: u32,
    pub cursor: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchHit {
    pub segment_id: String,
    pub run_id: String,
    pub review_pass_id: String,
    pub item_id: String,
    pub item_revision: i64,
    pub snapshot_generation: i64,
    pub producing_generation: i64,
    pub sources: Vec<SourceReference>,
    pub uri: String,
    pub snippet: String,
    pub rank: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub coverage: String,
    pub position: String,
    pub next_cursor: Option<String>,
    pub total: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Frozen {
    hits: Vec<SearchHit>,
    sources: Vec<SourceReference>,
    coverage: String,
    position: String,
    offset: usize,
    expires_at_ms: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Segment {
    id: String,
    run_id: String,
    generation: i64,
    name: String,
    pass: String,
    item: String,
    revision: i64,
    sources: Vec<SourceReference>,
    text: String,
}
#[derive(Clone)]
pub enum SearchIndex {
    Postgresql(PgPool),
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn opaque() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
async fn bounded<T>(f: impl std::future::Future<Output = Result<T, sqlx::Error>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(2), f)
        .await
        .map_err(|_| anyhow!("storage_unavailable"))?
        .map_err(|_| anyhow!("storage_unavailable"))
}

/// A stream skip acknowledges delivery, not a run's indexed corpus. In
/// particular, an old SQLite worker may reach this after a PostgreSQL cutover;
/// it must never manufacture `search_applied` for that replacement index.
const PROJECTION_BATCH: i64 = 256;

async fn owner_suffix(
    store: &crate::session_store::Store,
    pg: &PgPool,
    database: &str,
) -> Result<(i64, Vec<i64>)> {
    let prior:i64=bounded(sqlx::query_scalar("SELECT COALESCE((SELECT checkpoint FROM review_storage_projection_cursors_v1 WHERE database_id=$1),0)").bind(database).fetch_one(pg)).await?;
    ensure!(
        owner::database(store)? == database,
        super::StorageError::Integrity
    );
    let ids = bounded(
        sqlx::query_scalar(
            "SELECT a.event_id FROM public.publication_acceptances a
             JOIN public.session_stores s USING(store_id)
             WHERE a.store_id=$1 AND s.import_sha256=$2 AND a.event_id>$3
             ORDER BY a.event_id LIMIT $4",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(prior)
        .bind(PROJECTION_BATCH)
        .fetch_all(&store.pg),
    )
    .await?;
    Ok((prior, ids))
}

/// One set-based suffix read, irrespective of the acknowledged prefix size.
/// The writer lock also fences resets; a suffix captured before a rewind cannot
/// jump over the newly missing prefix.
async fn advance_remote_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    database: &str,
    basis: i64,
    ids: &[i64],
) -> Result<i64> {
    let saved:i64=sqlx::query_scalar("SELECT COALESCE((SELECT checkpoint FROM review_storage_projection_cursors_v1 WHERE database_id=$1),0)").bind(database).fetch_one(&mut **tx).await?;
    ensure!(saved >= basis, super::StorageError::RouteChanged);
    ensure!(
        ids.len() <= PROJECTION_BATCH as usize,
        "projection_batch_too_large"
    );
    let checkpoint:i64=sqlx::query_scalar("WITH suffix AS (SELECT id FROM unnest($2::bigint[]) AS id WHERE id>$3), gap AS (SELECT MIN(s.id) AS id FROM suffix s LEFT JOIN review_storage_projection_events_v1 e ON e.database_id=$1 AND e.event_id=s.id WHERE e.event_id IS NULL) SELECT COALESCE(MAX(s.id),$3) FROM suffix s CROSS JOIN gap g WHERE g.id IS NULL OR s.id<g.id")
        .bind(database).bind(ids).bind(saved).fetch_one(&mut **tx).await?;
    if checkpoint > saved {
        sqlx::query("INSERT INTO review_storage_projection_cursors_v1 VALUES($1,$2) ON CONFLICT(database_id) DO UPDATE SET checkpoint=GREATEST(review_storage_projection_cursors_v1.checkpoint,excluded.checkpoint)")
        .bind(database).bind(checkpoint).execute(&mut **tx).await?;
    }
    Ok(checkpoint)
}

async fn acknowledge_remote_stream(
    pg: &PgPool,
    event: (String, i64, i64, Vec<i64>),
) -> Result<()> {
    acknowledge_stream(pg, event, None).await
}

async fn acknowledge_stream(
    pg: &PgPool,
    (database, event, basis, ids): (String, i64, i64, Vec<i64>),
    comparison: Option<(owner::Fence<'_>, RunId, i64)>,
) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut tx = pg.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(&database)
            .execute(&mut *tx)
            .await?;
        // A worker from before the reset cannot reinsert the old receipt.
        if let Some((fence, run, generation)) = comparison {
            fence.verify(&mut tx, run, generation).await?;
        }
        sqlx::query(
            "INSERT INTO review_storage_projection_events_v1 VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(&database)
        .bind(event)
        .execute(&mut *tx)
        .await?;
        advance_remote_tx(&mut tx, &database, basis, &ids).await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|_| super::StorageError::Unavailable)?
}

/// Also called on idle projector ticks: closing a historical gap can leave more
/// than one bounded suffix to advance even when all local events are acked.
async fn advance_remote_checkpoint(pool: &PgPool, pg: &PgPool) -> Result<i64> {
    let store=crate::session_store::get(pool).ok_or(super::StorageError::Unavailable)?;
    let database=owner::database(&store)?.to_owned();
    let (basis,ids)=owner_suffix(&store,pg,&database).await?;
    if ids.is_empty() {
        return Ok(basis);
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut tx = pg.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(&database)
            .execute(&mut *tx)
            .await?;
        let checkpoint = advance_remote_tx(&mut tx, &database, basis, &ids).await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(checkpoint)
    })
    .await
    .map_err(|_| super::StorageError::Unavailable)?
}

/// Administrative migration path; runtime roles need no CREATE privilege.
pub async fn initialize_backend(pool: &PgPool) -> Result<()> {
    bounded(sqlx::raw_sql(include_str!("search/postgres.sql")).execute(pool)).await?;
    Ok(())
}

impl SearchIndex {
    pub async fn postgresql(pool: PgPool) -> Result<Self> {
        let exists: bool = bounded(
            sqlx::query_scalar(
                "SELECT to_regclass('review_storage_projection_cursors_v1') IS NOT NULL",
            )
            .fetch_one(&pool),
        )
        .await?;
        ensure!(exists, "review_storage_search_schema_missing");
        Ok(Self::Postgresql(pool))
    }
    async fn install(
        &self,
        run: RunId,
        generation: i64,
        segments: &[Segment],
        event: Option<(String, i64, i64, Vec<i64>)>,
        fence: Option<owner::Fence<'_>>,
    ) -> Result<i64> {
        match self {
            Self::Postgresql(pg) => {
                tokio::time::timeout(Duration::from_secs(2), async {
                    let mut tx = pg.begin().await?;
                    if let Some((database, _, _, _)) = &event {
                        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
                            .bind(database)
                            .execute(&mut *tx)
                            .await?;
                    }
                    if let Some(fence) = fence {
                        fence.verify(&mut tx, run, generation).await?;
                    }
                    if !segments.is_empty() {
                        let mut serialized = Vec::with_capacity(segments.len());
                        for s in segments {
                            serialized.push((s, serde_json::to_string(&s.sources)?));
                        }
                        for chunk in serialized.chunks(500) {
                            let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
                                "INSERT INTO review_storage_search_segments(segment_id,run_id,generation,name,pass_id,item_id,item_revision,sources_json,body) ",
                            );
                            qb.push_values(chunk, |mut b, (s, sources_json)| {
                                b.push_bind(&s.id)
                                    .push_bind(&s.run_id)
                                    .push_bind(s.generation)
                                    .push_bind(&s.name)
                                    .push_bind(&s.pass)
                                    .push_bind(&s.item)
                                    .push_bind(s.revision)
                                    .push_bind(sources_json)
                                    .push_bind(&s.text);
                            });
                            qb.push(" ON CONFLICT DO NOTHING");
                            qb.build().execute(&mut *tx).await?;
                        }
                    }
                    sqlx::query(
                        "INSERT INTO review_storage_search_applied(run_id,generation) VALUES($1,$2) ON CONFLICT DO NOTHING",
                    )
                    .bind(run.to_string())
                    .bind(generation)
                    .execute(&mut *tx)
                    .await?;
                    let checkpoint = if let Some((database, event, basis, ids)) = event {
                        sqlx::query(
                            "INSERT INTO review_storage_projection_events_v1 VALUES($1,$2) ON CONFLICT DO NOTHING",
                        )
                        .bind(&database)
                        .bind(event)
                        .execute(&mut *tx)
                        .await?;
                        advance_remote_tx(&mut tx,&database,basis,&ids).await?
                    } else { 0 };
                    tx.commit().await?;
                    Ok::<_, anyhow::Error>(checkpoint)
                })
                .await
                .map_err(|_| anyhow!("storage_unavailable"))?
            }
        }
    }
    /// Metadata-only phase. Never loads index text before native P113 authorization.
    async fn metadata(&self, run: RunId) -> Result<Vec<Segment>> {
        // Bound transferred/decoded source metadata before allocating rows.
        let metadata_bytes:i64=match self {
            Self::Postgresql(pg)=>bounded(sqlx::query_scalar("SELECT COALESCE(SUM(octet_length(sources_json)::bigint+octet_length(segment_id)+octet_length(name)+octet_length(pass_id)+octet_length(item_id)),0)::bigint FROM (SELECT sources_json,segment_id,name,pass_id,item_id FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 LIMIT 16385) s").bind(run.to_string()).fetch_one(pg)).await?,
        };
        ensure!(metadata_bytes <= 8 * 1024 * 1024, "search_overloaded");
        match self {
            Self::Postgresql(pg) => {
                let rows=bounded(sqlx::query("SELECT segment_id,run_id,generation,name,pass_id,item_id,item_revision,sources_json FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 LIMIT 16385").bind(run.to_string()).fetch_all(pg)).await?;
                rows.into_iter()
                    .map(|r| {
                        Ok(Segment {
                            id: r.try_get(0)?,
                            run_id: r.try_get(1)?,
                            generation: r.try_get(2)?,
                            name: r.try_get(3)?,
                            pass: r.try_get(4)?,
                            item: r.try_get(5)?,
                            revision: r.try_get(6)?,
                            sources: serde_json::from_str(r.try_get::<&str, _>(7)?)?,
                            text: String::new(),
                        })
                    })
                    .collect()
            }
        }
    }
    async fn matches(
        &self,
        allowed: &[Segment],
        query: &str,
    ) -> Result<Vec<(Segment, String, u32)>> {
        if allowed.is_empty() {
            return Ok(vec![]);
        }
        let text_bytes: i64 = match self {
            Self::Postgresql(pg) => {
                let mut query=sqlx::QueryBuilder::<sqlx::Postgres>::new("SELECT COALESCE(SUM(octet_length(body)::bigint),0)::bigint FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND segment_id IN (");
                {
                    let mut ids = query.separated(",");
                    for segment in allowed {
                        ids.push_bind(&segment.id);
                    }
                }
                query.push(")");
                bounded(query.build_query_scalar().fetch_one(pg)).await?
            }
        };
        ensure!(text_bytes <= 8 * 1024 * 1024, "search_overloaded");
        let authorized = allowed
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect::<BTreeMap<_, _>>();
        match self {
            Self::Postgresql(pg) => {
                let mut q=sqlx::QueryBuilder::<sqlx::Postgres>::new("SELECT segment_id,left(body,320),ts_rank(search_vector,plainto_tsquery('simple',");
                q.push_bind(query)
                    .push(")) FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND segment_id IN (");
                {
                    let mut ids = q.separated(",");
                    for s in allowed {
                        ids.push_bind(&s.id);
                    }
                }
                q.push(") AND search_vector @@ plainto_tsquery('simple',")
                    .push_bind(query)
                    .push(")");
                let rows = bounded(q.build().fetch_all(pg)).await?;
                rows.into_iter()
                    .map(|r| {
                        let id: String = r.try_get(0)?;
                        let rank: f32 = r.try_get(2)?;
                        Ok((
                            (*authorized
                                .get(id.as_str())
                                .ok_or_else(|| anyhow!("integrity_mismatch"))?)
                            .clone(),
                            r.try_get(1)?,
                            (rank.max(0.0) * 1_000_000.0) as u32,
                        ))
                    })
                    .collect()
            }
        }
    }
    async fn snippet(&self, hit: &SearchHit) -> Result<String> {
        match self {
            Self::Postgresql(pg) => bounded(
                sqlx::query_scalar(
                    "SELECT left(body,320) FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND segment_id=$1",
                )
                .bind(&hit.segment_id)
                .fetch_one(pg),
            )
            .await,
        }
    }
    /// Compute coverage from one index snapshot for every visible generation.
    /// A later generation never stands in for a gap in earlier history.
    async fn covers(&self, run: RunId, sources: &[SourceReference]) -> Result<bool> {
        if sources.is_empty() {
            return Ok(true);
        }
        let run = run.to_string();
        match self {
            Self::Postgresql(pg) => {
                let generations = sources.iter()
                    .map(|s| s.producing_generation)
                    .collect::<Vec<_>>();
                bounded(sqlx::query_scalar(
                    "SELECT NOT EXISTS (
                        SELECT 1 FROM UNNEST($2::BIGINT[]) AS wanted(generation)
                        WHERE NOT EXISTS (
                            SELECT 1 FROM review_storage_search_applied a
                            WHERE a.store_id=current_setting('chainworks.store_id')
                              AND a.run_id=$1 AND a.generation=wanted.generation
                        )
                    )"
                ).bind(run).bind(generations).fetch_one(pg)).await
            }
        }
    }

    #[cfg(test)]
    pub async fn search(
        &self,
        pool: &PgPool,
        recipient: &Recipient,
        request: &SearchRequest,
    ) -> Result<SearchPage> {
        let scope = snapshots::scope(pool, recipient.run_id()).await?;
        self.search_guarded(&scope, recipient, request, None).await
    }
    async fn search_guarded(
        &self,
        access: snapshots::Access<'_>,
        recipient: &Recipient,
        request: &SearchRequest,
        admission: Option<i64>,
    ) -> Result<SearchPage> {
        let started = std::time::Instant::now();
        let mut phase = "preflight";
        let result = self.read_page(access, recipient, request, admission, &mut phase).await;
        if let Err(error) = &result {
            if error.to_string() == "storage_unavailable" || error.is::<sqlx::Error>() {
                let reason = error.downcast_ref::<sqlx::Error>()
                    .map(super::failure_class).unwrap_or("unavailable");
                tracing::warn!(target:"db::pool", phase, reason,
                    elapsed_ms=started.elapsed().as_millis() as u64, "search stopped before release");
            }
        }
        result
    }

    async fn read_page(
        &self,
        access: snapshots::Access<'_>,
        recipient: &Recipient,
        request: &SearchRequest,
        admission: Option<i64>,
        phase: &mut &'static str,
    ) -> Result<SearchPage> {
        ensure!(
            (1..=100).contains(&request.limit)
                && matches!(request.language.as_str(), "ru" | "en" | "auto")
                && !request.query.trim().is_empty()
                && request.query.len() <= 4096
                && request.query.split_whitespace().count() <= 64,
            "invalid_search_request"
        );
        let request_hash = sha256_hex(
            serde_json::to_vec(&(
                INDEX_VERSION,
                &request.query,
                &request.language,
                &request.review_pass_id,
                request.limit,
            ))?
            .as_slice(),
        );
        let _work = snapshots::work(recipient)?;
        let policy = snapshots::preflight(access, recipient, &[])
            .await
            .map_err(|error| {
                if request.cursor.is_some() {
                    anyhow!("search_snapshot_expired")
                } else {
                    error
                }
            })?;
        let mut corpus_token = None;
        let mut frozen = if let Some(token) = &request.cursor {
            *phase = "cursor";
            let (corpus, frozen) = snapshots::load(
                access,
                token,
                &serde_json::to_string(recipient)?,
                &request_hash,
                policy.policy_version,
            )
            .await?;
            snapshots::preflight(access, recipient, &frozen.sources)
                .await
                .map_err(|_| anyhow!("search_snapshot_expired"))?;
            corpus_token = Some(corpus);
            frozen
        } else {
            let mut sources = vec![];
            let mut corpus = BTreeMap::new();
            *phase = "versions";
            let versions = snapshots::versions(access, recipient.run_id()).await?;
            ensure!(versions.len() <= 16384, "search_overloaded");
            let candidates: Vec<_> = versions
                .into_iter()
                .filter(|(name, _, _, decisions)| super::is_review_output(name) || *decisions)
                .map(|(name, generation, hash, _)| SourceReference {
                    run_id: recipient.run_id(),
                    name,
                    producing_generation: generation,
                    source_sha256: hash,
                })
                .collect();
            *phase = "corpus_policy";
            let groups: Vec<_> = candidates.iter().map(std::slice::from_ref).collect();
            let visible = snapshots::allowed(access, recipient, &groups, policy.policy_version).await?;
            for (source, permit) in candidates.into_iter().zip(visible) {
                if permit {
                    let generation = source.producing_generation;
                    corpus.insert((source.name.clone(), generation), source.clone());
                    sources.push(source);
                }
            }
            *phase = "coverage";
            let complete = self.covers(recipient.run_id(), &sources).await?;
            // The search snapshot pins the authorized corpus, not the global run
            // head: a denied-only publication must not alter exposed hit metadata.
            let snapshot_generation = sources
                .iter()
                .map(|source| source.producing_generation)
                .max()
                .unwrap_or(0);
            let mut release_sources = sources
                .into_iter()
                .map(|source| {
                    (
                        (
                            source.name.clone(),
                            source.producing_generation,
                            source.source_sha256.clone(),
                        ),
                        source,
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let mut allowed = vec![];
            let mut hits = vec![];
            *phase = "metadata";
            let metadata = self.metadata(recipient.run_id()).await?;
            ensure!(metadata.len() <= 16384, "search_overloaded");
            let candidates: Vec<_> = metadata
                .into_iter()
                .filter(|segment| {
                    corpus.contains_key(&(segment.name.clone(), segment.generation))
                        && request.review_pass_id.as_ref().is_none_or(|p| p == &segment.pass)
                        && !segment.sources.is_empty()
                })
                .collect();
            // The complete source intersection must pass before any body
            // reads, matching or ranking. Preserve the metadata order.
            *phase = "segment_policy";
            let groups: Vec<_> = candidates.iter().map(|s| s.sources.as_slice()).collect();
            let visible = snapshots::allowed(access, recipient, &groups, policy.policy_version).await?;
            for (segment, permit) in candidates.into_iter().zip(visible) {
                if !permit {
                    continue;
                }
                ensure!(allowed.len() < snapshots::MAX_CORPUS, "search_overloaded");
                for source in &segment.sources {
                    release_sources.insert(
                        (
                            source.name.clone(),
                            source.producing_generation,
                            source.source_sha256.clone(),
                        ),
                        source.clone(),
                    );
                    ensure!(release_sources.len() <= 32768, "search_overloaded");
                }
                allowed.push(segment);
            }
            *phase = "matches";
            for (segment, snippet, rank) in self.matches(&allowed, &request.query).await? {
                let uri = format!(
                    "chainworks://runs/{}/workflow-outputs/{}/{}",
                    segment.run_id, segment.generation, segment.name
                );
                hits.push(SearchHit {
                    segment_id: segment.id,
                    run_id: segment.run_id,
                    review_pass_id: segment.pass,
                    item_id: segment.item,
                    item_revision: segment.revision,
                    snapshot_generation,
                    producing_generation: segment.generation,
                    sources: segment.sources,
                    uri,
                    snippet,
                    rank,
                });
            }
            hits.sort_by(|a, b| {
                b.rank.cmp(&a.rank).then_with(|| {
                    (&a.run_id, &a.review_pass_id, &a.item_id, a.item_revision).cmp(&(
                        &b.run_id,
                        &b.review_pass_id,
                        &b.item_id,
                        b.item_revision,
                    ))
                })
            });
            Frozen {
                hits,
                sources: release_sources.into_values().collect(),
                coverage: if complete { "complete" } else { "lagging" }.into(),
                position: opaque(),
                offset: 0,
                expires_at_ms: now() + TTL_MS,
            }
        };
        let end = (frozen.offset + request.limit as usize).min(frozen.hits.len());
        *phase = "snippets";
        let mut hits = frozen.hits[frozen.offset..end].to_vec();
        for hit in &mut hits {
            if hit.snippet.is_empty() {
                hit.snippet = self.snippet(hit).await?;
            }
        }
        before_search_snapshot_release(recipient).await;
        *phase = "release";
        let next_cursor = snapshots::release(
            access,
            recipient,
            &request_hash,
            policy.policy_version,
            &mut frozen,
            end,
            corpus_token.as_deref(),
            admission,
        )
        .await?;
        Ok(SearchPage {
            hits,
            coverage: frozen.coverage,
            position: frozen.position,
            next_cursor,
            total: frozen.hits.len(),
        })
    }
}
pub async fn index_for(pool: &PgPool, run: RunId) -> Result<SearchIndex> {
    let route = snapshots::route(pool, run).await?;
    ensure!(route.state == "active", super::StorageError::Unavailable);
    index_for_backend(pool, &route.backend).await
}
pub(crate) async fn index_for_backend(pool: &PgPool, backend: &str) -> Result<SearchIndex> {
    ensure!(backend == super::POSTGRES_BACKEND, super::StorageError::RouteChanged);
    let store = crate::session_store::get(pool).ok_or(super::StorageError::Unavailable)?;
    SearchIndex::postgresql(store.pg.clone()).await
}

pub async fn search(
    pool: &PgPool,
    recipient: &Recipient,
    request: &SearchRequest,
) -> Result<SearchPage> {
    search_for_verification(pool, recipient, request).await
}

/// Select the index and bind final admission to the very same route epoch.
async fn search_routed(
    pool: &PgPool,
    recipient: &Recipient,
    request: &SearchRequest,
    admission: Option<i64>,
) -> Result<SearchPage> {
    let scope = snapshots::scope(pool, recipient.run_id()).await?;
    let index = index_for_backend(pool, &scope.route.backend).await?;
    index
        .search_guarded(
            &scope,
            recipient,
            request,
            admission,
        )
        .await
}

pub(crate) async fn search_owned(
    store: &std::sync::Arc<crate::session_store::Store>,
    recipient: &Recipient,
    request: &SearchRequest,
    revision: i64,
) -> Result<SearchPage> {
    ensure!(
        revision >= 0 && snapshots::admitted_owner(store, revision).await?,
        "search_quality_proof_required"
    );
    let scope = snapshots::bound_scope(store.clone(), recipient.run_id()).await?;
    ensure!(
        scope.route.backend == super::POSTGRES_BACKEND,
        super::StorageError::RouteChanged
    );
    let index = SearchIndex::postgresql(store.pg.clone()).await?;
    index
        .search_guarded(
            &scope,
            recipient,
            request,
            Some(revision),
        )
        .await
}

/// Public readers pass the effective revision obtained from the engine's
/// current-source/native-proof admission authority. Recheck it at SQL release.
pub async fn search_with_admission(
    pool: &PgPool,
    recipient: &Recipient,
    request: &SearchRequest,
    expected_revision: i64,
) -> Result<SearchPage> {
    if expected_revision < 0 {
        ensure!(
            expected_revision == -1
                && std::env::var("MODE").as_deref() == Ok("test")
                && super::is_fixture_backend(pool).await?,
            "search_quality_proof_required"
        );
    } else {
        let admitted = snapshots::admitted(pool, expected_revision).await?;
        ensure!(admitted, "search_quality_proof_required");
    }
    search_routed(pool, recipient, request, Some(expected_revision)).await
}

/// INTERNAL native quality fixture path. No serialized success flag or
/// production configuration can manufacture a fixture backend registration.
pub async fn search_for_verification(
    pool: &PgPool,
    recipient: &Recipient,
    request: &SearchRequest,
) -> Result<SearchPage> {
    search_with_admission(pool, recipient, request, -1).await
}

/// Rebuild one accepted generation. Preparing and losing candidates have no
/// workflow version and therefore cannot be indexed through this entry point.
async fn generation_segments(
    pool: &PgPool,
    run: RunId,
    generation: i64,
) -> Result<Vec<Segment>> {
    let refs:Vec<(String,String)>=sqlx::query_as("SELECT name,sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=$2 ORDER BY name").bind(run.to_string()).bind(generation).fetch_all(pool).await?;
    let accepted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_output_generations WHERE run_id=$1 AND generation=$2)",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_one(pool)
    .await?;
    ensure!(accepted, "not_found");
    let mut segments = vec![];
    for (name, hash) in refs {
        let fragments=sqlx::query("SELECT fragment_id,candidate_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,decision_id FROM review_storage_decisions WHERE run_id=$1 AND generation=$2 AND name=$3 ORDER BY fragment_id").bind(run.to_string()).bind(generation).bind(&name).fetch_all(pool).await?;
        if !super::is_review_output(&name) && fragments.is_empty() {
            continue;
        }
        let original = if super::is_review_output(&name) {
            Some(read_accepted_bytes(pool, run, &name, generation).await?)
        } else {
            None
        };
        let mut decisions = Vec::with_capacity(fragments.len());
        for fragment in fragments {
            let decision_id: String = fragment.try_get(8)?;
            let source_hash: String = fragment.try_get(3)?;
            ensure!(source_hash == hash, super::StorageError::Integrity);
            let bytes =
                super::decisions::read_fragment(pool, run, &name, generation, &decision_id).await?;
            decisions.push(bytes);
        }
        append_segments(
            &mut segments,
            run,
            generation,
            &name,
            &hash,
            original.as_deref(),
            &decisions,
        )?;
    }
    Ok(segments)
}

fn append_segments(
    segments: &mut Vec<Segment>,
    run: RunId,
    generation: i64,
    name: &str,
    hash: &str,
    original: Option<&[u8]>,
    decisions: &[Vec<u8>],
) -> Result<()> {
    let mut entries = vec![];
    if let Some(body) = original {
        if let Ok(text) = std::str::from_utf8(body) {
            if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(text) {
                if let Some(map) = value.as_object_mut() {
                    map.remove("review_item_decisions");
                }
                collect_items(&value, &mut entries);
            }
            if entries.is_empty() && decisions.is_empty() {
                entries.push((name.to_owned(), 1, name.to_owned(), text.to_owned(), vec![]));
            }
        }
    }
    for bytes in decisions {
        collect_items(&serde_json::from_slice(bytes)?, &mut entries);
    }
    let source = SourceReference {
        run_id: run,
        name: name.to_owned(),
        producing_generation: generation,
        source_sha256: hash.to_owned(),
    };
    for (item, revision, pass, text, mut item_sources) in entries {
        item_sources.insert(0, source.clone());
        item_sources.dedup();
        segments.push(Segment {
            id: sha256_hex(
                format!(
                    "{run}:{generation}:{name}:{pass}:{item}:{revision}:{}",
                    sha256_hex(text.as_bytes())
                )
                .as_bytes(),
            ),
            run_id: run.to_string(),
            generation,
            name: name.to_owned(),
            pass,
            item,
            revision,
            sources: item_sources,
            text,
        });
    }
    Ok(())
}
pub async fn project_generation(
    pool: &PgPool,
    index: &SearchIndex,
    run: RunId,
    generation: i64,
) -> Result<()> {
    let segments = generation_segments(pool, run, generation).await?;
    index.install(run, generation, &segments, None, None).await.map(drop)
}

fn collect_items(
    value: &serde_json::Value,
    result: &mut Vec<(String, i64, String, String, Vec<SourceReference>)>,
) {
    match value {
        serde_json::Value::Object(map) if map.get("item_id").and_then(|v| v.as_str()).is_some() => {
            let item = map["item_id"].as_str().unwrap().to_owned();
            let revision = map
                .get("item_revision")
                .and_then(|v| v.as_i64())
                .unwrap_or(1);
            let pass = map
                .get("review_pass_id")
                .or_else(|| map.get("source_review_pass_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("review")
                .to_owned();
            let mut sources = vec![];
            collect_sources(value, &mut sources);
            result.push((item, revision, pass, value.to_string(), sources));
        }
        serde_json::Value::Object(map) => {
            for value in map.values() {
                collect_items(value, result);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_items(value, result);
            }
        }
        _ => {}
    }
}
fn collect_sources(value: &serde_json::Value, result: &mut Vec<SourceReference>) {
    if let Ok(source) = serde_json::from_value::<SourceReference>(value.clone()) {
        if source.validate().is_ok() && !result.contains(&source) {
            result.push(source);
        }
        return;
    }
    match value {
        serde_json::Value::Object(map) => {
            for value in map.values() {
                collect_sources(value, result);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_sources(value, result);
            }
        }
        _ => {}
    }
}

/// Apply out-of-order delivery without treating MAX(event_id) as a checkpoint.
/// The PostgreSQL projection, event receipt and contiguous cursor commit
/// together. Only historical index fixtures record a local acknowledgement.
pub async fn project_event(pool: &PgPool, event_id: i64) -> Result<i64> {
    let store = crate::session_store::get(pool).ok_or(super::StorageError::Unavailable)?;
    owner::project_owned(&store, event_id).await
}

/// Run inside the final fenced repair transaction. No stale search page or
/// acknowledgement may survive publication of the restored epoch.
pub(super) async fn reset_held_tx(
    tx:&mut sqlx::PgConnection, store:&crate::session_store::Store, runs:&[RunId],
) -> Result<()> {
    owner::rewind_held(tx,store,runs).await
}

/// Internal exact-byte materialization, independent of the search projection.
pub async fn read_accepted_bytes(
    pool: &PgPool,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<Vec<u8>> {
    let store = crate::session_store::get(pool).ok_or(super::StorageError::Unavailable)?;
    if super::is_review_output(name) {
        // A command may hold the writer while the last confirmed publication
        // is still readable. Pin that exact frontier and the route, acceptance
        // and candidate rows in PostgreSQL for the duration of verification.
        let confirmed = || {
            crate::session_store::authority::native::require_confirmed(&store)
                .map_err(|_| super::StorageError::Unavailable)?;
            Ok::<_, super::StorageError>((store.execution_confirmed(), store.execution_token()))
        };
        let frontier = confirmed()?;
        let read = tokio::time::timeout(super::REMOTE_DEADLINE,
            owner_segments::review_body(&store, run, name, generation, &frontier))
            .await.map_err(|_| super::StorageError::Unavailable)?;
        ensure!(confirmed()? == frontier, super::StorageError::Unavailable);
        return read.map_err(|err| if err.is::<sqlx::Error>() {
            super::StorageError::Unavailable.into()
        } else { err })?.ok_or_else(|| super::StorageError::Missing.into());
    }
    let version = crate::repos::workflow_outputs::read_at(pool, run, name, generation)
        .await?
        .ok_or(super::StorageError::Missing)?;
    ensure!(
        version.generation == generation,
        super::StorageError::Missing
    );
    Ok(version.content.into_bytes())
}

/// A separate bounded worker follows accepted events. A broken dependency in
/// one run does not occupy a continuation worker or suppress another run's work.
pub async fn run_projector(pool: PgPool, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){return}},_ = tick.tick()=>{}}
        let Some(store) = crate::session_store::get(&pool) else {
            tracing::error!("Search projector lost the execution owner");
            return;
        };
        if advance_remote_checkpoint(&pool, &store.pg).await.is_err() {
            tracing::debug!("review storage checkpoint advancement deferred");
        }
        let Ok(events) = owner::pending(&store).await else { continue };
        let mut tasks = tokio::task::JoinSet::new();
        for event in events {
            while tasks.len() >= 8 {
                tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){tasks.shutdown().await;return}},_ = tasks.join_next()=>{}}
            }
            let pool = pool.clone();
            tasks.spawn(async move {
                if project_event(&pool, event).await.is_err() {
                    tracing::debug!(event_id = event, "review storage projection deferred");
                }
            });
        }
        while !tasks.is_empty() {
            tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){tasks.shutdown().await;return}},_ = tasks.join_next()=>{}}
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LanguageSearchMetrics {
    pub total_queries: usize,
    pub top3_hits: usize,
    pub top3_recall: f64,
    pub verified_citations: usize,
    pub verified_citation_rate: f64,
    pub cyrillic_losses: usize,
    pub mandatory_id_losses: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BackendBilingualMetrics {
    pub backend: String,
    pub en: LanguageSearchMetrics,
    pub ru: LanguageSearchMetrics,
    pub source_auth_leaks: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BilingualSearchQualityReport {
    pub schema_version: String,
    pub corpus_items: usize,
    pub manifest_verified: bool,
    pub postgresql_candidate: BackendBilingualMetrics,
    pub passed: bool,
}

struct P113BilingualCase {
    source_run_id: &'static str,
    source_sha256: &'static str,
    item_id: &'static str,
    en_summary: &'static str,
    en_quote: &'static str,
    en_query: &'static str,
    ru_summary: &'static str,
    ru_quote: &'static str,
    ru_query: &'static str,
}

const P113_BILINGUAL_CASES: &[P113BilingualCase] = &[
    P113BilingualCase {
        source_run_id: "07c0635c-da69-45c7-b0c4-85b261c8b834",
        source_sha256: "8a314b0b177e9c13f6006a4b62416ad7bc7b83f9789b6bc12aa8943add070dc3",
        item_id: "lift-p084-r5-010",
        en_summary: "Run rollout-contract lint behind a bounded global semaphore and expose queued, running, timeout, retry-exhausted, and backpressured counts.",
        en_quote: "expose queued, running, timeout, retry-exhausted, and backpressured counts",
        en_query: "bounded global semaphore backpressured counts",
        ru_summary: "Запускать lint контракта выката за ограниченным глобальным семафором и показывать счётчики очереди, выполнения, таймаутов и отложенных проверок.",
        ru_quote: "глобальным семафором и показывать счётчики очереди",
        ru_query: "глобальным семафором счётчики очереди",
    },
    P113BilingualCase {
        source_run_id: "0e6e657a-a11a-4fef-aee5-e4452c697ca3",
        source_sha256: "83dce28869be8b6481492f168d30f1bbc646b9a7dd3504e6af647f6f4de86b94",
        item_id: "SLB-02",
        en_summary: "Define budget snapshot refresh semantics and require per-metric freshness preservation in the durable DTO or writer behavior.",
        en_quote: "require per-metric freshness preservation in the durable DTO",
        en_query: "budget snapshot refresh semantics freshness",
        ru_summary: "Обновлять снимок бюджета с сохранением свежести каждой метрики, если показатели собраны в разное время и требуют слияния.",
        ru_quote: "снимок бюджета с сохранением свежести каждой метрики",
        ru_query: "снимок бюджета свежести метрики время",
    },
    P113BilingualCase {
        source_run_id: "1517fe8b-15f7-4d51-b108-5552cfe37c0f",
        source_sha256: "2163cd634681a3bcab728815c2294707a48f0143b682cb75877c64ac6b13bc38",
        item_id: "apple-arch-r7-nb-002",
        en_summary: "Prove that reopened windows present capability/readback or first-load placeholder state deterministically instead of flashing stale content.",
        en_quote: "reopened windows present capability/readback or first-load placeholder state",
        en_query: "reopened windows placeholder state stale content",
        ru_summary: "Восстановленное окно без сохранённых строк должно детерминированно показывать заглушку первого запуска вместо устаревших данных.",
        ru_quote: "Восстановленное окно без сохранённых строк",
        ru_query: "Восстановленное окно сохранённых строк заглушку",
    },
    P113BilingualCase {
        source_run_id: "260ec20f-549a-487c-9bbe-698166801218",
        source_sha256: "1018f756540017fdfd5f2f767e8b5520aac753befe05ef4f1aac802d6a3a420d",
        item_id: "MACOS-076-R14-002",
        en_summary: "Add a native Reveal in Finder context-menu action for resolved evidence paths alongside Copy Path.",
        en_quote: "native Reveal in Finder context-menu action for resolved evidence paths",
        en_query: "Reveal in Finder evidence paths",
        ru_summary: "Добавить в контекстное меню нативное действие показа файла доказательства в Finder рядом с копированием пути.",
        ru_quote: "показа файла доказательства в Finder",
        ru_query: "файла доказательства Finder контекстное меню",
    },
    P113BilingualCase {
        source_run_id: "2c74aef7-739c-4ac6-baa0-f67ca36cc7ef",
        source_sha256: "ef64202a2f3d2dba1595f468024e5bbf7b64cbb01e3513e987419e3179362b2e",
        item_id: "MACOS-P089-R16-NB-001",
        en_summary: "Narrow-width inspector implementation should avoid inline table-row expansion jitter by evaluating a bottom detail pane or split view.",
        en_quote: "avoid inline table-row expansion jitter",
        en_query: "inspector inline expansion jitter split view",
        ru_summary: "Чтобы избежать скачка строки при раскрытии инспектора в узком окне, рассмотреть нижнюю панель или сплит вместо встроенного раскрытия.",
        ru_quote: "избежать скачка строки при раскрытии инспектора",
        ru_query: "скачка строки раскрытии инспектора узком окне",
    },
    P113BilingualCase {
        source_run_id: "4dd7c886-e7b4-4f6d-8afe-f76d63bf268d",
        source_sha256: "a6ec93198392fc2eb6d00c70ad70998b0e06f35a0f9c69b42b4bd15fcf3554b9",
        item_id: "API-NB-005",
        en_summary: "Pin UTF-8 encoding, object key ordering, null handling, integer formatting, and checkpoint metadata ordering for checkpoint_hash.",
        en_quote: "Pin UTF-8 encoding, object key ordering, null handling",
        en_query: "encoding object key ordering checkpoint_hash",
        ru_summary: "Зафиксировать кодировку UTF-8, порядок ключей объекта, обработку null и порядок метаданных контрольной суммы аудита.",
        ru_quote: "порядок ключей объекта, обработку null",
        ru_query: "порядок ключей контрольной суммы аудита",
    },
    P113BilingualCase {
        source_run_id: "5130f641-768f-45e9-8562-015367637657",
        source_sha256: "ad0b149d5613d4308531cdc29075f6abe2cc0a99185aee653c590a5736fb4515",
        item_id: "P070-R16-IMPL-ADV-003",
        en_summary: "Implement one monotonic deadline per phase with remaining-budget clipping, explicit legal settlement transitions, and repeat-call idempotence.",
        en_quote: "Implement one monotonic deadline per phase with remaining-budget clipping",
        en_query: "monotonic deadline phase clipping settlement",
        ru_summary: "Ограничить оставшееся время единым монотонным сроком на весь этап с явными переходами завершения и идемпотентностью повтора.",
        ru_quote: "единым монотонным сроком на весь этап",
        ru_query: "монотонным сроком этап переходами завершения",
    },
    P113BilingualCase {
        source_run_id: "6b36bf79-50fc-40c4-9736-68100eea8ab7",
        source_sha256: "ea39ecf2c72d15b5e34c254ff12c35b45bb06cb219bbf8b5bfa0020d1082d94b",
        item_id: "P080-R28-LIFT-NB-001",
        en_summary: "Separate system wake, app activation, and subscription reconnect. Avoid describing didWakeNotification as App Nap resume.",
        en_quote: "Avoid describing didWakeNotification as App Nap resume",
        en_query: "App Nap system wake didWakeNotification",
        ru_summary: "Отделить приостановку приложения в App Nap от пробуждения всей системы и восстановления подключения подписки.",
        ru_quote: "приостановку приложения в App Nap от пробуждения",
        ru_query: "приостановку приложения App Nap пробуждения системы",
    },
    P113BilingualCase {
        source_run_id: "8456e930-8a67-42f1-a5fe-83e34597857b",
        source_sha256: "939c9bbe4ad19ff5288962d8d9a4813b7868124af0d2faa061a19cbd00e7140e",
        item_id: "ARCH-NB-004",
        en_summary: "Define a deterministic retention policy before implementation: protected entries, collapsible entries, eviction order.",
        en_quote: "protected entries, collapsible entries, eviction order",
        en_query: "deterministic retention policy protected entries eviction",
        ru_summary: "Определить политику удержания истории до реализации: защищённые записи, сворачиваемые записи и порядок вытеснения первыми.",
        ru_quote: "защищённые записи, сворачиваемые записи и порядок вытеснения",
        ru_query: "защищённые записи порядок вытеснения истории",
    },
    P113BilingualCase {
        source_run_id: "976f3d1b-31d8-43ef-a3d7-c9940c7086ab",
        source_sha256: "4ff523c0c1704094e41e5f66f713b1b34669f931be5cf4f0c8392e644e52146b",
        item_id: "REL-NB-005",
        en_summary: "Add implementation fixtures for controlled shutdown: stop claiming new queued rows, mark or release unstarted workers, and verify drain recovery.",
        en_quote: "stop claiming new queued rows, mark or release unstarted workers",
        en_query: "controlled shutdown queued rows unstarted workers",
        ru_summary: "Проверить завершение оставшейся работы при штатной остановке или пропуске сигнала работоспособности в бюджете 10 минут.",
        ru_quote: "завершение оставшейся работы при штатной остановке",
        ru_query: "оставшейся работы штатной остановке сигнала",
    },
    P113BilingualCase {
        source_run_id: "e2f7c47c-ae4c-44fd-9b80-13a473623767",
        source_sha256: "956e65719814c06567a69514fe554eb793f98aafbc7e161e5c7b999ec963a22e",
        item_id: "UI-072-001",
        en_summary: "Add empty-state specification: centered 'checkmark.seal' icon with 'All caught up' text when no approvals are pending.",
        en_quote: "centered 'checkmark.seal' icon with 'All caught up' text",
        en_query: "approval empty specification All caught up",
        ru_summary: "В пустом списке согласований, когда ни одного запроса нет, отобразить центрированную иконку и текст о завершении.",
        ru_quote: "пустом списке согласований, когда ни одного запроса нет",
        ru_query: "списке согласований запроса пустом",
    },
    P113BilingualCase {
        source_run_id: "e49976db-8995-495a-901c-beb0ef545cc5",
        source_sha256: "459af459975d530c36b0fb0ebeeb63214f0f425868d7e155f20b389d5a1e0bd7",
        item_id: "OBS-RO-001",
        en_summary: "Pin exact label sets and per-metric series-count budgets, explicitly excluding unbounded run or stage ids from metric labels.",
        en_quote: "excluding unbounded run or stage ids from metric labels",
        en_query: "cardinality metric budgets excluding unbounded run",
        ru_summary: "Зафиксировать наборы меток и бюджет серий для каждой метрики, исключив неограниченные идентификаторы запуска и этапа.",
        ru_quote: "бюджет серий для каждой метрики",
        ru_query: "бюджет серий метрики меток",
    },
];

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn contains_cyrillic(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{0400}'..='\u{04FF}').contains(&ch))
}

fn load_verified_studies_items() -> Result<(bool, BTreeMap<(String, String), serde_json::Value>)> {
    let studies_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("docs/evidence/2026-12-09-review-context/studies");
    let manifest_path = studies_dir.join("retrieval-source-manifest.json");
    if !manifest_path.exists() {
        return Ok((false, BTreeMap::new()));
    }
    let manifest: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    let mut loaded = BTreeMap::new();
    for spec in P113_BILINGUAL_CASES {
        let entry = manifest
            .iter()
            .find(|item| item["run_id"].as_str() == Some(spec.source_run_id))
            .ok_or_else(|| anyhow!("missing P113 manifest run {}", spec.source_run_id))?;
        ensure!(
            entry["sha256"].as_str() == Some(spec.source_sha256),
            "P113 manifest sha256 mismatch for {}",
            spec.source_run_id
        );
        let rel = entry["snapshot_path"]
            .as_str()
            .ok_or_else(|| anyhow!("missing P113 snapshot_path"))?;
        let raw = std::fs::read(studies_dir.join(rel))?;
        ensure!(
            sha256_hex(&raw) == spec.source_sha256,
            "P113 source file sha256 mismatch for {}",
            spec.source_run_id
        );
        let parsed: serde_json::Value = serde_json::from_slice(&raw)?;
        let item = parsed["items"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["id"].as_str() == Some(spec.item_id))
            })
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "missing P113 item {} in {}",
                    spec.item_id,
                    spec.source_run_id
                )
            })?;
        let item_text = serde_json::to_string(&item)?;
        ensure!(
            item_text.contains(spec.en_quote),
            "P113 source item {} missing expected quote",
            spec.item_id
        );
        loaded.insert(
            (spec.source_run_id.to_owned(), spec.item_id.to_owned()),
            item,
        );
    }
    Ok((true, loaded))
}

/// Qualification runs the fixed bilingual comparison in its isolated test
/// installation. Admission verifies every counter from the source- and
/// executable-bound evidence while running exclusively on PostgreSQL.
pub fn verify_bilingual_quality(raw: &[u8]) -> Result<BilingualSearchQualityReport> {
    let report:BilingualSearchQualityReport=serde_json::from_slice(raw)?;
    let (manifest, _) = load_verified_studies_items()?;
    let count=P113_BILINGUAL_CASES.len();
    ensure!(manifest && report.manifest_verified && report.passed
        && report.schema_version=="p113_bilingual_search_quality_v2"
        && report.corpus_items==count && count>0
        && report.postgresql_candidate.backend==super::POSTGRES_BACKEND,
        "bilingual_manifest_unverified");
    {
        let backend = &report.postgresql_candidate;
        ensure!(backend.source_auth_leaks==0, "source_authorization_mismatch");
        for language in [&backend.en,&backend.ru] {
            ensure!(language.total_queries==count && language.cyrillic_losses==0
                && language.mandatory_id_losses==0
                && language.top3_hits==count && language.verified_citations==count
                && language.top3_recall==1.0 && language.verified_citation_rate==1.0,
                "search_quality_incomplete");
        }
    }
    Ok(report)
}

#[cfg(not(test))]
#[inline(always)]
async fn before_search_snapshot_release(_: &Recipient) {}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::repos::review_source_access as access;

    async fn evaluate_postgres(studies_items:&BTreeMap<(String,String),serde_json::Value>) -> Result<BackendBilingualMetrics> {
        let pool=crate::pg_fixture::open("").await?;
    crate::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await?;

    let run = RunId::new();
    let idea = domain::ids::IdeaId::new().to_string();
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'p113-eval','bilingual','now')",
    )
    .bind(&idea)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES($1,$2,'running','wf','wf','unused','unused','now','review')")
        .bind(run.to_string())
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')")
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;

    let mut expected_outputs: Vec<(&P113BilingualCase, String, i64)> = Vec::new();
    for (idx, spec) in P113_BILINGUAL_CASES.iter().enumerate() {
        let output_name = format!("proposal_review_p113_{idx:02}");
        let mut obj = serde_json::Map::new();
        // Alphabetically first so left(body, 320) / substr(body, 1, 320) preserves both RU Cyrillic and EN text.
        obj.insert("a_ru_summary".into(), serde_json::json!(spec.ru_summary));
        obj.insert("b_en_summary".into(), serde_json::json!(spec.en_summary));
        obj.insert("item_id".into(), serde_json::json!(spec.item_id));
        obj.insert("item_revision".into(), serde_json::json!(1));
        obj.insert(
            "review_pass_id".into(),
            serde_json::json!("p113-bilingual-eval"),
        );
        obj.insert(
            "source_run_id".into(),
            serde_json::json!(spec.source_run_id),
        );
        obj.insert(
            "source_sha256".into(),
            serde_json::json!(spec.source_sha256),
        );
        if let Some(source_item) =
            studies_items.get(&(spec.source_run_id.to_owned(), spec.item_id.to_owned()))
        {
            obj.insert("source_item".into(), source_item.clone());
        }
        let body = serde_json::Value::Object(obj).to_string();
        let outputs = BTreeMap::from([(output_name.clone(), body)]);
        let generation = crate::repos::workflow_outputs::commit(
            &pool,
            &crate::repos::workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: idx as i64,
                idempotency_key: &format!("p113-eval-{idx:02}"),
                inputs: &[],
                outputs: &outputs,
            },
        )
        .await?;
        let event_id: i64 = sqlx::query_scalar(
            "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=$2",
        )
        .bind(run.to_string())
        .bind(generation)
        .fetch_one(&pool)
        .await?;
        project_event(&pool, event_id).await?;
        expected_outputs.push((spec, output_name, generation));
    }

    // Add a restricted/revoked item with unique RU/EN canary terms.
    let restricted_name = "proposal_review_p113_restricted".to_owned();
    let restricted_body = serde_json::json!({
        "a_ru_summary": "закрытый_канареечный_источник конфиденциальный фрагмент не должен утечь",
        "b_en_summary": "restricted_canary_token confidential fragment must never leak",
        "item_id": "P113-RESTRICTED-CANARY",
        "item_revision": 1,
        "review_pass_id": "p113-bilingual-eval",
    })
    .to_string();
    let restricted_gen = crate::repos::workflow_outputs::commit(
        &pool,
        &crate::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: expected_outputs.len() as i64,
            idempotency_key: "p113-eval-restricted",
            inputs: &[],
            outputs: &BTreeMap::from([(restricted_name.clone(), restricted_body)]),
        },
    )
    .await?;
    let restricted_event: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=$2",
    )
    .bind(run.to_string())
    .bind(restricted_gen)
    .fetch_one(&pool)
    .await?;
    project_event(&pool, restricted_event).await?;

    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "p113-eval-reader".to_owned(),
    };
    let authorized_recipient = Recipient::Principal {
        run_id: run,
        principal_id: "p113-eval-admin".to_owned(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[access::PolicyRule {
            recipient: recipient.clone(),
            source_name: restricted_name,
            allowed: false,
        }],
    )
    .await?;

    // Verify the authorized reader can see the restricted item, while the restricted recipient gets 0 hits/0 total.
    let admin_check = search(
        &pool,
        &authorized_recipient,
        &SearchRequest {
            query: "restricted_canary_token".into(),
            language: "en".into(),
            review_pass_id: Some("p113-bilingual-eval".into()),
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    ensure!(
        admin_check.total == 1 && admin_check.hits.len() == 1,
        "authorized baseline missing restricted canary item"
    );

    let mut source_auth_leaks = 0usize;
    for (lang, canary_query) in [
        ("en", "restricted_canary_token"),
        ("ru", "закрытый_канареечный_источник"),
    ] {
        let leak_page = search(
            &pool,
            &recipient,
            &SearchRequest {
                query: canary_query.into(),
                language: lang.into(),
                review_pass_id: Some("p113-bilingual-eval".into()),
                limit: 10,
                cursor: None,
            },
        )
        .await?;
        if leak_page.total > 0 || !leak_page.hits.is_empty() {
            source_auth_leaks += 1;
        }
    }

    let mut en_top3 = 0usize;
    let mut en_citations = 0usize;
    let mut en_id_losses = 0usize;
    let mut ru_top3 = 0usize;
    let mut ru_citations = 0usize;
    let mut ru_id_losses = 0usize;
    let mut ru_cyrillic_losses = 0usize;

    for (spec, output_name, generation) in &expected_outputs {
        // EN query
        let en_page = search(
            &pool,
            &recipient,
            &SearchRequest {
                query: spec.en_query.into(),
                language: "en".into(),
                review_pass_id: Some("p113-bilingual-eval".into()),
                limit: 3,
                cursor: None,
            },
        )
        .await?;
        if let Some(hit) = en_page
            .hits
            .iter()
            .take(3)
            .find(|h| h.item_id == spec.item_id)
        {
            en_top3 += 1;
            let has_mandatory_ids = hit.item_id == spec.item_id
                && hit.sources.iter().any(|s| {
                    s.name == *output_name
                        && s.producing_generation == *generation
                        && !s.source_sha256.is_empty()
                });
            if !has_mandatory_ids {
                en_id_losses += 1;
            } else if let Ok(bytes) =
                read_accepted_bytes(&pool, run, output_name, *generation).await
            {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if !text.contains('\u{FFFD}')
                        && text.contains(spec.en_quote)
                        && text.contains(spec.source_run_id)
                        && text.contains(spec.source_sha256)
                        && !hit.snippet.is_empty()
                    {
                        en_citations += 1;
                    }
                }
            }
        } else {
            en_id_losses += 1;
        }

        // RU query
        let ru_page = search(
            &pool,
            &recipient,
            &SearchRequest {
                query: spec.ru_query.into(),
                language: "ru".into(),
                review_pass_id: Some("p113-bilingual-eval".into()),
                limit: 3,
                cursor: None,
            },
        )
        .await?;
        if let Some(hit) = ru_page
            .hits
            .iter()
            .take(3)
            .find(|h| h.item_id == spec.item_id)
        {
            ru_top3 += 1;
            if hit.snippet.contains('\u{FFFD}') || !contains_cyrillic(&hit.snippet) {
                ru_cyrillic_losses += 1;
            }
            let has_mandatory_ids = hit.item_id == spec.item_id
                && hit.sources.iter().any(|s| {
                    s.name == *output_name
                        && s.producing_generation == *generation
                        && !s.source_sha256.is_empty()
                });
            if !has_mandatory_ids {
                ru_id_losses += 1;
            } else if let Ok(bytes) =
                read_accepted_bytes(&pool, run, output_name, *generation).await
            {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if text.contains('\u{FFFD}') || !contains_cyrillic(text) {
                        ru_cyrillic_losses += 1;
                    } else if text.contains(spec.ru_quote)
                        && text.contains(spec.source_run_id)
                        && text.contains(spec.source_sha256)
                    {
                        ru_citations += 1;
                    }
                } else {
                    ru_cyrillic_losses += 1;
                }
            }
        } else {
            ru_id_losses += 1;
        }
    }

    pool.close().await;

    let total = expected_outputs.len();
    Ok(BackendBilingualMetrics {
        backend: crate::review_storage::POSTGRES_BACKEND.to_owned(),
        en: LanguageSearchMetrics {
            total_queries: total,
            top3_hits: en_top3,
            top3_recall: en_top3 as f64 / total as f64,
            verified_citations: en_citations,
            verified_citation_rate: en_citations as f64 / total as f64,
            cyrillic_losses: 0,
            mandatory_id_losses: en_id_losses,
        },
        ru: LanguageSearchMetrics {
            total_queries: total,
            top3_hits: ru_top3,
            top3_recall: ru_top3 as f64 / total as f64,
            verified_citations: ru_citations,
            verified_citation_rate: ru_citations as f64 / total as f64,
            cyrillic_losses: ru_cyrillic_losses,
            mandatory_id_losses: ru_id_losses,
        },
        source_auth_leaks,
    })
}


    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn bilingual_p113_postgresql_preserves_citations_and_access() -> Result<()> {
        let (manifest_verified,studies)=load_verified_studies_items()?;
        ensure!(manifest_verified,"search_quality_source_manifest_unverified");
        let report=BilingualSearchQualityReport{
            passed:true,manifest_verified,schema_version:"p113_bilingual_search_quality_v2".into(),
            corpus_items:P113_BILINGUAL_CASES.len(),
            postgresql_candidate:evaluate_postgres(&studies).await?,
        };
        let report=verify_bilingual_quality(&serde_json::to_vec(&report)?)?;
        assert!(report.passed);
        assert_eq!(report.corpus_items, 12);
        assert_eq!(report.postgresql_candidate.en.top3_hits, 12);
        assert_eq!(report.postgresql_candidate.ru.top3_hits, 12);
        assert_eq!(report.postgresql_candidate.en.verified_citations, 12);
        assert_eq!(report.postgresql_candidate.ru.verified_citations, 12);
        assert_eq!(report.postgresql_candidate.source_auth_leaks, 0);
        if let Some(directory) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT") {
            let directory = PathBuf::from(directory);
            std::fs::create_dir_all(&directory)?;
            std::fs::write(
                directory.join("bilingual-search.json"),
                serde_json::to_vec_pretty(&report)?,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod bounded_projection_tests {
    use super::*;

    async fn insert_projection_prefix(pg:&PgPool,database:&str,count:i64)->Result<()> {
        sqlx::query("INSERT INTO public.publication_acceptances
            (store_id,event_id,run_id,generation,candidate_id,manifest_hash,request_hash,receipt_json,route_epoch,accepted_at_ms)
            SELECT $1,id,'run',id,id::text,repeat('a',64),repeat('b',64),'{}',1,1
            FROM generate_series(1::bigint,$2) id")
            .bind(database).bind(count).execute(pg).await?;
        Ok(())
    }

    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Statements(Arc<AtomicUsize>);
    impl tracing::Subscriber for Statements {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Fields(bool);
            impl tracing::field::Visit for Fields {
                fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    let value = format!("{value:?}");
                    if value.contains("SELECT EXISTS")
                        && value.contains("review_storage_projection_events_v1")
                    {
                        self.0 = true;
                    }
                }
            }
            let mut fields = Fields(false);
            event.record(&mut fields);
            if fields.0 {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn review_storage_write_cost_idle_projector_keeps_its_checkpoint_tuple() -> Result<()> {
        let pool=crate::pg_fixture::open("").await?;
        let store=crate::session_store::get(&pool).unwrap();
        let pg=store.pg.clone();
        let database=store.id.clone();
        insert_projection_prefix(&pg,&database,1).await?;
        let original: String = sqlx::query_scalar(
            "INSERT INTO review_storage_projection_cursors_v1 VALUES ($1,1) RETURNING xmin::text"
        ).bind(&database).fetch_one(&pg).await?;
        assert_eq!(advance_remote_checkpoint(&pool, &pg).await?, 1);
        let after: String = sqlx::query_scalar(
            "SELECT xmin::text FROM review_storage_projection_cursors_v1 WHERE database_id=$1"
        ).bind(&database).fetch_one(&pg).await?;
        assert_eq!(original, after, "idle polling must not rewrite a durable checkpoint");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn acknowledged_prefix_does_not_add_remote_statements() -> Result<()> {
        use tracing::instrument::WithSubscriber;
        let pool=crate::pg_fixture::open("").await?;
        let store=crate::session_store::get(&pool).unwrap();
        let pg=store.pg.clone();
        let database=store.id.clone();
        insert_projection_prefix(&pg,&database,2049).await?;
        sqlx::query("INSERT INTO review_storage_projection_events_v1 SELECT $1,id FROM generate_series(1,2048) id").bind(&database).execute(&pg).await?;
        sqlx::query("INSERT INTO review_storage_projection_cursors_v1 VALUES($1,2048)")
            .bind(&database)
            .execute(&pg)
            .await?;
        let statements = Arc::new(AtomicUsize::new(0));
        async {
            let (basis,ids)=owner_suffix(&store,&pg,&database).await?;
            assert_eq!(basis,2048);assert_eq!(ids,vec![2049]);
            acknowledge_remote_stream(&pg,(database.clone(),2049,basis,ids)).await
        }.with_subscriber(Statements(statements.clone())).await?;
        let checkpoint: i64 = sqlx::query_scalar(
            "SELECT checkpoint FROM review_storage_projection_cursors_v1 WHERE database_id=$1",
        )
        .bind(&database)
        .fetch_one(&pg)
        .await?;
        assert_eq!(checkpoint, 2049);
        assert!(
            statements.load(Ordering::Relaxed) <= 2,
            "acknowledged prefix added {} remote per-event probes",
            statements.load(Ordering::Relaxed)
        );
        Ok(())
    }
    #[tokio::test]
    async fn quarantined_search_rejects_new_and_retained_cursors_and_source_writes() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        let idea = domain::ids::IdeaId::new().to_string();
        let run = RunId::new();
        let stage = domain::ids::StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'test','test','unused','unused','now')").bind(run.to_string()).bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        for i in 0..3 {
            let name = format!("proposal_review_quarantine_{i}");
            crate::repos::workflow_outputs::commit(
                &pool,
                &crate::repos::workflow_outputs::CommitOutputs {
                    run_id: run,
                    stage_execution_id: &stage,
                    agent_execution_id: None,
                    expected_generation: i,
                    idempotency_key: &name,
                    inputs: &[],
                    outputs: &BTreeMap::from([(name.clone(), "finding accepted history".into())]),
                },
            )
            .await?;
        }
        for id in 1..=3 {
            project_event(&pool, id).await?;
        }
        let recipient = Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        };
        let mut request = SearchRequest {
            query: "finding".into(),
            language: "auto".into(),
            review_pass_id: None,
            limit: 1,
            cursor: None,
        };
        let first = search(&pool, &recipient, &request).await?;
        assert_eq!(first.hits.len(), 1);
        request.cursor = first.next_cursor;
        assert_eq!(search(&pool, &recipient, &request).await?.hits.len(), 1);
        sqlx::query(
            "INSERT INTO review_source_quarantine VALUES($1,'unconfined_provider_source_conflict')",
        )
        .bind(run.to_string())
        .execute(&pool)
        .await?;
        // A quarantine closes release even for previously admitted
        // continuations. Only the frozen comparison had local cursors.
        assert!(request.cursor.is_some());
        assert!(search(&pool, &recipient, &request).await.is_err());
        request.cursor = None;
        assert!(search(&pool, &recipient, &request).await.is_err());
        assert!(
            sqlx::query("UPDATE workflow_output_versions SET content='tamper' WHERE run_id=$1")
                .bind(run.to_string())
                .execute(&pool)
                .await
                .is_err()
        );
        assert!(sqlx::query("DELETE FROM review_source_quarantine")
            .execute(&pool)
            .await
            .is_err());
        Ok(())
    }
}

#[cfg(test)]
mod fts_release_tests {
    use super::*;
    use crate::repos::review_source_access::{
        self as real_access, AccessError, PolicyRule,
    };
    use crate::writer::DbWriter;
    use anyhow::Context;
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    };
    use tokio::sync::Notify;
    use tracing::{span, subscriber::Interest, Event, Metadata, Subscriber};

    #[derive(Default)]
    struct Work {
        recording: AtomicBool,
        queries: AtomicU64,
        scalar_inputs: AtomicU64,
        input_batches: AtomicU64,
    }

    impl Work {
        fn reset(&self) {
            self.queries.store(0, Ordering::SeqCst);
            self.scalar_inputs.store(0, Ordering::SeqCst);
            self.input_batches.store(0, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct Shape {
        scalar: bool,
        batch: bool,
    }
    impl tracing::field::Visit for Shape {
        fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "db.statement" {
                let value = value.trim_start();
                self.scalar = value.starts_with("SELECT kind,source_generation,source_sha256,basis_json FROM public.workflow_output_input_provenance");
                self.batch = value.starts_with("SELECT name,kind,source_generation,source_sha256,basis_json");
            }
        }
    }
    struct Counter(Arc<Work>);
    impl Subscriber for Counter {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == "sqlx::query"
        }
        fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
            if self.enabled(metadata) {
                Interest::always()
            } else {
                Interest::never()
            }
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &Event<'_>) {
            if event.metadata().target() != "sqlx::query"
                || !self.0.recording.load(Ordering::SeqCst)
            {
                return;
            }
            self.0.queries.fetch_add(1, Ordering::SeqCst);
            let mut shape = Shape::default();
            event.record(&mut shape);
            if shape.scalar {
                self.0.scalar_inputs.fetch_add(1, Ordering::SeqCst);
            }
            if shape.batch {
                self.0.input_batches.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
        fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
            Some(tracing::metadata::LevelFilter::TRACE)
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Mode {
        Production,
        DirectReference,
    }
    #[derive(Debug)]
    struct Measurement {
        queries: u64,
        reads: u64,
        scalar_inputs: u64,
        input_batches: u64,
        probe_queries: u64,
        probe_reads: u64,
        receipt: Option<serde_json::Value>,
        typed_error: Option<String>,
        after_auth_queries: u64,
        after_auth_reads: u64,
    }
    #[derive(Default)]
    struct Pause {
        entered: Notify,
        proceed: Notify,
    }
    struct Observation {
        run: RunId,
        mode: Mode,
        work: Option<Arc<Work>>,
        pause: Option<Arc<Pause>>,
        measurements: Mutex<Vec<Measurement>>,
    }
    tokio::task_local! { static CURRENT: Arc<Observation>; }
    pub(super) async fn before_search_snapshot_release(recipient: &Recipient) {
        let state = CURRENT.try_with(Arc::clone).ok();
        if let Some(pause) = state
            .filter(|s| s.run == recipient.run_id())
            .and_then(|s| s.pause.clone())
        {
            pause.entered.notify_one();
            pause.proceed.notified().await;
        }
    }

    // This observer is present only on test builds.
    // Capture only relation counters outside the measured authorization.
    // The total below includes every scan, index lookup and fetched row.
    async fn graph_work(conn: &mut sqlx::PgConnection) -> Result<std::collections::BTreeMap<String, [i64; 4]>> {
        let rows: Vec<(String, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT relname::text,seq_scan,seq_tup_read,coalesce(idx_scan,0),coalesce(idx_tup_fetch,0)
             FROM pg_stat_xact_user_tables WHERE schemaname='public' AND current_setting('track_counts')='on'"
        ).fetch_all(conn).await?;
        Ok(rows.into_iter().map(|(name, a, b, c, d)| (name, [a,b,c,d])).collect())
    }

    pub(super) async fn measure_graph(
        conn:&mut sqlx::PgConnection,store:&crate::session_store::Store,
        frontier:i64,recipient:&Recipient,roots:&[SourceReference]
    ) -> Result<real_access::search_postgres::SearchGraph> {
        let Some(state)=CURRENT.try_with(Arc::clone).ok().filter(|s|s.run==recipient.run_id()) else {
            return real_access::search_graph(conn,store,frontier,recipient,roots).await;
        };
        let mut probe_queries=0;
        let mut probe_reads=0;
        let mut before=0;
        let mut counters = std::collections::BTreeMap::new();
        if let Some(work)=&state.work {
            let start=crate::pg_fixture::transaction_reads(conn).await?;
            work.reset();
            work.recording.store(true,Ordering::SeqCst);
            for _ in 0..3 {
                sqlx::query("SELECT store_id FROM public.session_stores WHERE store_id=$1")
                    .bind(&store.id).fetch_one(&mut *conn).await?;
            }
            work.recording.store(false,Ordering::SeqCst);
            counters = graph_work(conn).await?;
            before=crate::pg_fixture::transaction_reads(conn).await?;
            probe_queries=work.queries.load(Ordering::SeqCst);
            probe_reads=before-start;
            work.reset();
            work.recording.store(true,Ordering::SeqCst);
        }
        let call=real_access::search_graph(conn,store,frontier,recipient,roots);
        let result=match state.mode {
            Mode::Production=>call.await,
            Mode::DirectReference=>real_access::search_postgres::DIRECT_INPUTS.scope((),call).await,
        };
        let (queries,reads,scalar_inputs,input_batches,after_auth_queries,after_auth_reads)=
            if let Some(work)=&state.work {
                work.recording.store(false,Ordering::SeqCst);
                let queries=work.queries.load(Ordering::SeqCst);
                let reads=crate::pg_fixture::transaction_reads(conn).await?-before;
                let mut total = 0i64;
                for (name, end) in graph_work(conn).await? {
                    let start = counters.get(&name).context("missing relation at FTS release start")?;
                    let work: [i64; 4] = std::array::from_fn(|i| end[i] - start[i]);
                    if work != [0; 4] {
                        eprintln!("FTS graph {:?} {name} seq_scan/rows/index_scan/rows {work:?}", state.mode);
                    }
                    total += work.iter().sum::<i64>();
                }
                ensure!(u64::try_from(total)? == reads, "FTS work breakdown mismatch");
                sqlx::query("SELECT 1").execute(&mut *conn).await?;
                (queries,reads,work.scalar_inputs.load(Ordering::SeqCst),
                    work.input_batches.load(Ordering::SeqCst),work.queries.load(Ordering::SeqCst),
                    crate::pg_fixture::transaction_reads(conn).await?-before)
            }else{ (0,0,0,0,0,0) };
        let receipt=result.as_ref().ok().map(|g|serde_json::to_value(&g.receipt)).transpose()?;
        let typed_error=result.as_ref().err().map(|error| error.downcast_ref::<AccessError>()
            .map(|error|format!("{error:?}")).unwrap_or_else(||error.to_string()));
        state.measurements.lock().unwrap().push(Measurement {
            queries,reads,scalar_inputs,input_batches,probe_queries,probe_reads,
            receipt,typed_error,after_auth_queries,after_auth_reads
        });
        result
    }

    fn serial() -> &'static tokio::sync::Mutex<()> {
        static SERIAL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        SERIAL.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    struct Fixture {
        cleanup:crate::pg_fixture::Cleanup,
        pool:PgPool,
        writer:Arc<DbWriter>,
        index: SearchIndex,
        recipient: Recipient,
        request: SearchRequest,
        deny_name: String,
        roots: Vec<SourceReference>,
    }
    impl Fixture {
        async fn pinned() -> Result<Self> {
            let (pool,cleanup)=crate::pg_fixture::pinned().await?;
            // A process-wide SQL observer must count only this authorization.
            crate::review_storage::validation_prefetch::shutdown(&pool).await?;
            let writer=crate::writer::shared_writer_for(&pool).await.context("missing writer")?;
            let rows: Vec<(String, String)> = sqlx::query_as("SELECT run_id,sources_json FROM review_storage_accepted_items ORDER BY source_review_pass_id,review_pass_id,item_id,item_revision").fetch_all(&pool).await?;
            ensure!(rows.len() == 12, "pinned membership population changed");
            let run: RunId = rows[0].0.parse()?;
            let mut roots = Vec::new();
            for (row_run, json) in rows {
                ensure!(row_run == run.to_string(), "foreign pinned membership");
                for source in serde_json::from_str::<Vec<SourceReference>>(&json)? {
                    if !roots.contains(&source) {
                        roots.push(source);
                    }
                }
            }
            ensure!(roots.len() == 15, "pinned root population changed");
            let deny_name = roots[0].name.clone();
            let index=index_for(&pool,run).await?;
            let index_pool=crate::session_store::get(&pool).context("missing owner")?.pg.clone();
            let generations: Vec<i64> = sqlx::query_scalar("SELECT generation FROM workflow_output_generations WHERE run_id=$1 ORDER BY generation").bind(run.to_string()).fetch_all(&pool).await?;
            for generation in generations {
                project_generation(&pool, &index, run, generation).await?;
            }
            let body: String = sqlx::query_scalar("SELECT body FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 ORDER BY segment_id LIMIT 1").bind(run.to_string()).fetch_one(&index_pool).await?;
            // Pick an actual indexed word without modifying the accepted corpus.
            let query = body
                .split(|c: char| !c.is_alphabetic())
                .find(|word| word.len() >= 4)
                .context("real indexed body has no searchable word")?
                .to_owned();
            let request = SearchRequest {
                query,
                language: "auto".into(),
                review_pass_id: None,
                limit: 100,
                cursor: None,
            };
            Ok(Self {
                cleanup,pool,writer,
                index,
                recipient: Recipient::Principal {
                    run_id: run,
                    principal_id: "reader".into(),
                },
                request,
                deny_name,
                roots,
            })
        }

        // Exercise two real generations in one worklist. Neither the caller
        // hash nor the stored manifest proof may be shared across the pair.
        async fn cross_generation(&self, denied: bool) -> Result<()> {
            let store = crate::session_store::get(&self.pool).context("missing owner")?;
            let first = &self.roots[0];
            let next = self.roots.iter().find(|r| {
                r.producing_generation != first.producing_generation && r.name != first.name
            }).context("missing cross-generation membership")?;
            let mut forged = next.clone();
            forged.source_sha256 = "0".repeat(64);
            ensure!(forged.source_sha256 != next.source_sha256);
            let result = real_access::authorize_postgres(
                &store, &self.recipient, &[forged.clone(), first.clone()],
            ).await;
            if denied {
                ensure!(matches!(result.as_ref().err().and_then(|e| e.downcast_ref::<AccessError>()),
                    Some(AccessError::NotFound)), "forged hash disclosed a denied source");
                return Ok(());
            }
            ensure!(matches!(result.as_ref().err().and_then(|e| e.downcast_ref::<AccessError>()),
                Some(AccessError::IntegrityMismatch)), "accepted a forged hash");

            let pair = [first.clone(), next.clone()];
            let mut tx = store.pg.begin().await?;
            let frontier = store.execution_confirmed();
            real_access::search_graph(&mut tx, &store, frontier, &self.recipient, &pair).await?;
            let updated = sqlx::query(
                "UPDATE public.workflow_output_versions SET sha256=$5
                 WHERE store_id=$1 AND run_id=$2 AND generation=$3 AND name=$4 AND sha256=$6",
            ).bind(&store.id).bind(next.run_id.to_string()).bind(next.producing_generation)
             .bind(&next.name).bind(&forged.source_sha256).bind(&next.source_sha256)
             .execute(&mut *tx).await?;
            ensure!(updated.rows_affected() == 1, "wrong generation in release fixture");
            let damaged = real_access::search_graph(&mut tx, &store, frontier, &self.recipient, &pair).await;
            tx.rollback().await?;
            ensure!(matches!(damaged.err().and_then(|e| e.downcast::<crate::review_storage::StorageError>().ok()),
                Some(crate::review_storage::StorageError::Integrity)), "missed manifest mismatch");
            real_access::authorize_postgres(&store, &self.recipient, &pair).await?;
            Ok(())
        }

        async fn rows(&self) -> Result<(i64, i64)> {
            Ok((
                sqlx::query_scalar("SELECT COUNT(*) FROM public.review_storage_search_snapshots WHERE store_id=current_setting('chainworks.store_id')")
                    .fetch_one(&self.pool)
                    .await?,
                sqlx::query_scalar("SELECT COUNT(*) FROM public.review_storage_search_continuations WHERE store_id=current_setting('chainworks.store_id')")
                    .fetch_one(&self.pool)
                    .await?,
            ))
        }
        async fn close(self) -> Result<()> {
            self.writer.shutdown().await;
            self.pool.close().await;
            self.cleanup.await??;
            Ok(())
        }
    }

    fn observation(
        f: &Fixture,
        mode: Mode,
        work: Option<Arc<Work>>,
        pause: Option<Arc<Pause>>,
    ) -> Arc<Observation> {
        Arc::new(Observation {
            run: f.recipient.run_id(),
            mode,
            work,
            pause,
            measurements: Mutex::new(Vec::new()),
        })
    }
    fn signature(page: &SearchPage) -> Result<serde_json::Value> {
        Ok(
            serde_json::json!({"hits":serde_json::to_value(&page.hits)?,"coverage":page.coverage,"total":page.total}),
        )
    }

    #[tokio::test]
    #[ignore = "uses the sealed PostgreSQL fixture; run exact in an isolated process"]
    async fn fts_release_queued_metadata_avoids_repeated_raw_sql_on_actual_search() -> Result<()> {
        let _serial = serial().lock().await;
        let work = Arc::new(Work::default());
        tracing::subscriber::set_global_default(Counter(work.clone()))
            .map_err(|error| anyhow!("isolated query observer unavailable: {error}"))?;
        let mut orders = Vec::new();
        for order in [
            [Mode::DirectReference, Mode::Production],
            [Mode::Production, Mode::DirectReference],
        ] {
            let mut rows = Vec::new();
            for mode in order {
                let fixture = Fixture::pinned().await?;
                // Each arm restores the same sealed image into a *new* database.
                // Auto-analyze can run between restores. Start both orders with
                // statistics on all graph tables before enabling the counters.
                sqlx::query(
                    "ANALYZE public.execution_frontiers, public.session_stores,
                     public.publication_acceptances, public.publication_candidates,
                     public.publication_guards, public.publication_settlements,
                     public.workflow_output_generations, public.workflow_output_input_provenance,
                     public.workflow_output_versions",
                ).execute(&fixture.pool).await?;
                let state = observation(&fixture, mode, Some(work.clone()), None);
                let result = CURRENT
                    .scope(
                        state.clone(),
                        fixture
                            .index
                            .search(&fixture.pool, &fixture.recipient, &fixture.request),
                    )
                    .await;
                let closed = fixture.close().await;
                let measurements = std::mem::take(&mut *state.measurements.lock().unwrap());
                closed?;
                let page = result.context("real FTS search/release failed before work oracle")?;
                ensure!(
                    !page.hits.is_empty()
                        && page.coverage == "complete"
                        && page.next_cursor.is_none(),
                    "real pinned FTS page was not complete/nonempty"
                );
                ensure!(!page.position.is_empty(), "real corpus position missing");
                ensure!(
                    measurements.len() == 1,
                    "actual release observer was not called exactly once"
                );
                let measurement = measurements.into_iter().next().unwrap();
                ensure!(
                    measurement.probe_queries == 3 && measurement.probe_reads > 0,
                    "canonical PostgreSQL observer was not live"
                );
                ensure!(
                    measurement.queries > 0
                        && measurement.reads > 0
                        && measurement.scalar_inputs + measurement.input_batches > 0,
                    "actual canonical authorization work was not observed"
                );
                ensure!(
                    measurement.after_auth_queries == measurement.queries
                        && measurement.after_auth_reads == measurement.reads,
                    "authorization counter escaped its physical completion boundary"
                );
                ensure!(
                    measurement.typed_error.is_none() && measurement.receipt.is_some(),
                    "real release authorization did not succeed"
                );
                rows.push((mode, signature(&page)?, measurement));
            }
            ensure!(
                rows[0].1 == rows[1].1 && rows[0].2.receipt == rows[1].2.receipt,
                "candidate/control changed actual FTS hits or exact source receipt"
            );
            let (control, production) = if matches!(rows[0].0, Mode::DirectReference) {
                (rows.remove(0).2, rows.remove(0).2)
            } else {
                let production = rows.remove(0).2;
                (rows.remove(0).2, production)
            };
            orders.push((control, production));
        }
        // Both actual FTS searches and all physical writer/pool cleanup have
        // succeeded. Only the intended work regression may fail here.
        for (control, production) in orders {
            eprintln!("FTS release canonical work: control_queries={} control_reads={} production_queries={} production_reads={} control_scalar_inputs={} production_scalar_inputs={} production_batches={}", control.queries, control.reads, production.queries, production.reads, control.scalar_inputs, production.scalar_inputs, production.input_batches);
            assert!(production.queries < control.queries && production.reads < control.reads,
                "fts_release_kept_repeating_direct_authorization_sql: control={control:?}, production={production:?}");
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "uses the sealed PostgreSQL fixture on private canonical and FTS stores"]
    async fn fts_release_rechecks_changed_policy_before_retaining_real_page() -> Result<()> {
        let _serial = serial().lock().await;
        let mut outcomes = Vec::new();
        for deny in [false, true] {
            let fixture = Fixture::pinned().await?;
            fixture.cross_generation(false).await?;
            let pause = Arc::new(Pause::default());
            let state = observation(&fixture, Mode::Production, None, Some(pause.clone()));
            let before = fixture.rows().await?;
            let initial = real_access::authorize(&fixture.pool, &fixture.recipient, &[]).await?;
            let index = fixture.index.clone();
            let pool = fixture.pool.clone();
            let recipient = fixture.recipient.clone();
            let request = fixture.request.clone();
            let task = tokio::spawn(CURRENT.scope(state.clone(), async move {
                index.search(&pool, &recipient, &request).await
            }));
            let entered = tokio::time::timeout(Duration::from_secs(5), pause.entered.notified())
                .await
                .is_ok();
            let changed: Result<i64> = if entered {
                let rules = if deny {
                    vec![PolicyRule {
                        recipient: fixture.recipient.clone(),
                        source_name: fixture.deny_name.clone(),
                        allowed: false,
                    }]
                } else {
                    vec![]
                };
                real_access::configure(
                    &fixture.pool,
                    fixture.recipient.run_id(),
                    initial.policy_version,
                    &rules,
                )
                .await
            } else {
                Err(anyhow!("real page did not reach pre-release pause"))
            };
            pause.proceed.notify_one();
            let result = task.await;
            let after = fixture.rows().await;
            let refreshed: Result<_> = async {
                let version = changed
                    .as_ref()
                    .map_err(|error| anyhow!(error.to_string()))?;
                if deny {
                    fixture.cross_generation(true).await?;
                }
                let cleared = real_access::configure(
                    &fixture.pool,
                    fixture.recipient.run_id(),
                    *version,
                    &[],
                )
                .await?;
                let fresh_state = observation(&fixture, Mode::Production, None, None);
                let page = CURRENT
                    .scope(
                        fresh_state.clone(),
                        fixture
                            .index
                            .search(&fixture.pool, &fixture.recipient, &fixture.request),
                    )
                    .await?;
                let receipts = std::mem::take(&mut *fresh_state.measurements.lock().unwrap());
                Ok((cleared, page, receipts))
            }
            .await;
            let measurements = std::mem::take(&mut *state.measurements.lock().unwrap());
            let closed = fixture.close().await;
            outcomes.push((
                deny,
                entered,
                changed,
                result,
                before,
                after,
                refreshed,
                measurements,
                closed,
            ));
        }
        for (deny, entered, changed, result, before, after, refreshed, measurements, closed) in
            outcomes
        {
            closed?;
            ensure!(entered, "real page preparation was not paused");
            let version = changed?;
            ensure!(
                result?.unwrap_err().to_string() == "search_snapshot_expired",
                "release error mapping changed"
            );
            ensure!(
                after? == before,
                "fts_release_policy_change_retained_a_page"
            );
            ensure!(
                measurements.len() == 1,
                "failed release authorization was not observed"
            );
            if deny {
                ensure!(
                    measurements[0].typed_error.as_deref() == Some("NotFound"),
                    "current denial did not reach the actual typed authorization result"
                );
            } else {
                ensure!(
                    measurements[0]
                        .receipt
                        .as_ref()
                        .and_then(|r| r["policy_version"].as_i64())
                        == Some(version),
                    "actual release did not read the changed policy version"
                );
            }
            let (cleared, page, receipts) = refreshed?;
            ensure!(
                !page.hits.is_empty() && page.coverage == "complete",
                "fresh request did not recover after normal policy clear"
            );
            ensure!(
                receipts.len() == 1
                    && receipts[0]
                        .receipt
                        .as_ref()
                        .and_then(|r| r["policy_version"].as_i64())
                        == Some(cleared),
                "metadata or authority escaped the one fresh release call"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
use fts_release_tests::before_search_snapshot_release;
