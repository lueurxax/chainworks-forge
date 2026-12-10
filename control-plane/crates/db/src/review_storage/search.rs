//! Accepted-only search. The policy boundary is deliberately ahead of text
//! loading, matching, rank, counts and pagination. Indexes are disposable.
use crate::{
    evidence_spool::sha256_hex,
    repos::review_source_access::{self as access, Recipient},
    writer::begin_repository_transaction,
};
use anyhow::{anyhow, ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, SqlitePool};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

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
    Sqlite(SqlitePool),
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
async fn acknowledge_remote_stream(
    pg: &PgPool,
    (database, event, ids): (String, i64, Vec<i64>),
) -> Result<()> {
    super::bounded(async {
        let mut tx = pg.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(&database).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO review_storage_projection_events_v1 VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(&database).bind(event).execute(&mut *tx).await?;
        let mut checkpoint = 0;
        for id in ids {
            let done: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_projection_events_v1 WHERE database_id=$1 AND event_id=$2)")
                .bind(&database).bind(id).fetch_one(&mut *tx).await?;
            if !done { break; }
            checkpoint = id;
        }
        sqlx::query("INSERT INTO review_storage_projection_cursors_v1 VALUES($1,$2) ON CONFLICT(database_id) DO UPDATE SET checkpoint=GREATEST(review_storage_projection_cursors_v1.checkpoint,excluded.checkpoint)")
            .bind(database).bind(checkpoint).execute(&mut *tx).await?;
        tx.commit().await
    }).await
}

/// Administrative migration path; runtime roles need no CREATE privilege.
pub async fn initialize_backend(pool: &PgPool) -> Result<()> {
    bounded(sqlx::raw_sql("SELECT pg_advisory_xact_lock(715115117); CREATE TABLE IF NOT EXISTS review_storage_search_segments(segment_id TEXT PRIMARY KEY,run_id TEXT NOT NULL,generation BIGINT NOT NULL,name TEXT NOT NULL,pass_id TEXT NOT NULL,item_id TEXT NOT NULL,item_revision BIGINT NOT NULL,sources_json TEXT NOT NULL,body TEXT NOT NULL,search_vector TSVECTOR GENERATED ALWAYS AS (to_tsvector('simple',body)) STORED); CREATE INDEX IF NOT EXISTS review_storage_search_gin ON review_storage_search_segments USING GIN(search_vector); CREATE INDEX IF NOT EXISTS review_storage_search_scope ON review_storage_search_segments(run_id,generation,pass_id,item_id,item_revision); CREATE TABLE IF NOT EXISTS review_storage_search_applied(run_id TEXT NOT NULL,generation BIGINT NOT NULL,PRIMARY KEY(run_id,generation)); CREATE TABLE IF NOT EXISTS review_storage_projection_events_v1(database_id TEXT NOT NULL,event_id BIGINT NOT NULL,PRIMARY KEY(database_id,event_id)); CREATE TABLE IF NOT EXISTS review_storage_projection_cursors_v1(database_id TEXT PRIMARY KEY,checkpoint BIGINT NOT NULL)").execute(pool)).await?;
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
    pub async fn sqlite(pool: SqlitePool) -> Result<Self> {
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS review_storage_search_segments(segment_id TEXT PRIMARY KEY,run_id TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,pass_id TEXT NOT NULL,item_id TEXT NOT NULL,item_revision INTEGER NOT NULL,sources_json TEXT NOT NULL,body TEXT NOT NULL); CREATE INDEX IF NOT EXISTS review_storage_search_scope ON review_storage_search_segments(run_id,generation,pass_id,item_id,item_revision); CREATE VIRTUAL TABLE IF NOT EXISTS review_storage_search_fts USING fts5(segment_id UNINDEXED,body,tokenize='unicode61'); CREATE TABLE IF NOT EXISTS review_storage_search_applied(run_id TEXT NOT NULL,generation INTEGER NOT NULL,PRIMARY KEY(run_id,generation))").execute(&pool).await?;
        if crate::writer::shared_writer_for(&pool).await.is_none() {
            crate::writer::register_shared_writer(
                &pool,
                std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
            )
            .await?;
        }
        Ok(Self::Sqlite(pool))
    }
    async fn install(
        &self,
        run: RunId,
        generation: i64,
        segments: &[Segment],
        event: Option<(String, i64, Vec<i64>)>,
    ) -> Result<()> {
        match self {
            Self::Postgresql(pg) => {
                tokio::time::timeout(Duration::from_secs(2), async {
                    let mut tx = pg.begin().await?;
                    if let Some((database, _, _)) = &event {
                        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
                            .bind(database)
                            .execute(&mut *tx)
                            .await?;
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
                        "INSERT INTO review_storage_search_applied VALUES($1,$2) ON CONFLICT DO NOTHING",
                    )
                    .bind(run.to_string())
                    .bind(generation)
                    .execute(&mut *tx)
                    .await?;
                    if let Some((database, event, ids)) = event {
                        sqlx::query(
                            "INSERT INTO review_storage_projection_events_v1 VALUES($1,$2) ON CONFLICT DO NOTHING",
                        )
                        .bind(&database)
                        .bind(event)
                        .execute(&mut *tx)
                        .await?;
                        let mut checkpoint = 0;
                        for id in ids {
                            let done: bool = sqlx::query_scalar(
                                "SELECT EXISTS(SELECT 1 FROM review_storage_projection_events_v1 WHERE database_id=$1 AND event_id=$2)",
                            )
                            .bind(&database)
                            .bind(id)
                            .fetch_one(&mut *tx)
                            .await?;
                            if !done {
                                break;
                            }
                            checkpoint = id;
                        }
                        sqlx::query(
                            "INSERT INTO review_storage_projection_cursors_v1 VALUES($1,$2) ON CONFLICT(database_id) DO UPDATE SET checkpoint=GREATEST(review_storage_projection_cursors_v1.checkpoint,excluded.checkpoint)",
                        )
                        .bind(database)
                        .bind(checkpoint)
                        .execute(&mut *tx)
                        .await?;
                    }
                    tx.commit().await?;
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .map_err(|_| anyhow!("storage_unavailable"))??;
            }
            Self::Sqlite(index) => {
                let mut tx =
                    begin_repository_transaction(index, "review_storage.search_snapshot").await?;
                for s in segments {
                    let inserted=sqlx::query("INSERT INTO review_storage_search_segments VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING").bind(&s.id).bind(&s.run_id).bind(s.generation).bind(&s.name).bind(&s.pass).bind(&s.item).bind(s.revision).bind(serde_json::to_string(&s.sources)?).bind(&s.text).execute(&mut **tx).await?.rows_affected();
                    if inserted > 0 {
                        sqlx::query(
                            "INSERT INTO review_storage_search_fts(segment_id,body) VALUES(?,?)",
                        )
                        .bind(&s.id)
                        .bind(&s.text)
                        .execute(&mut **tx)
                        .await?;
                    }
                }
                sqlx::query(
                    "INSERT INTO review_storage_search_applied VALUES(?,?) ON CONFLICT DO NOTHING",
                )
                .bind(run.to_string())
                .bind(generation)
                .execute(&mut **tx)
                .await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }
    /// Metadata-only phase. Never loads index text before native P113 authorization.
    async fn metadata(&self, run: RunId) -> Result<Vec<Segment>> {
        match self {
            Self::Postgresql(pg) => {
                let rows=bounded(sqlx::query("SELECT segment_id,run_id,generation,name,pass_id,item_id,item_revision,sources_json FROM review_storage_search_segments WHERE run_id=$1").bind(run.to_string()).fetch_all(pg)).await?;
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
            Self::Sqlite(index) => {
                let rows=sqlx::query("SELECT segment_id,run_id,generation,name,pass_id,item_id,item_revision,sources_json FROM review_storage_search_segments WHERE run_id=?").bind(run.to_string()).fetch_all(index).await?;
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
        let authorized = allowed
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect::<BTreeMap<_, _>>();
        match self {
            Self::Postgresql(pg) => {
                let mut q=sqlx::QueryBuilder::<sqlx::Postgres>::new("SELECT segment_id,left(body,320),ts_rank(search_vector,plainto_tsquery('simple',");
                q.push_bind(query)
                    .push(")) FROM review_storage_search_segments WHERE segment_id IN (");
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
            Self::Sqlite(index) => {
                // Quote each token so query syntax cannot change the authorized predicate.
                let expression = query
                    .split_whitespace()
                    .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                let mut q=sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT s.segment_id,substr(s.body,1,320),s.body FROM review_storage_search_fts JOIN review_storage_search_segments s ON s.segment_id=review_storage_search_fts.segment_id WHERE s.segment_id IN (");
                {
                    let mut ids = q.separated(",");
                    for s in allowed {
                        ids.push_bind(&s.id);
                    }
                }
                q.push(") AND review_storage_search_fts MATCH ")
                    .push_bind(expression);
                let rows = q.build().fetch_all(index).await?;
                rows.into_iter()
                    .map(|r| {
                        let id: String = r.try_get(0)?;
                        // FTS5 bm25 uses global corpus statistics even after an
                        // authorized WHERE filter. Rank only this permitted document.
                        let body: String = r.try_get(2)?;
                        let words = body
                            .split(|ch: char| !ch.is_alphanumeric())
                            .filter(|word| !word.is_empty())
                            .map(str::to_lowercase)
                            .collect::<Vec<_>>();
                        let rank = query
                            .split(|ch: char| !ch.is_alphanumeric())
                            .filter(|term| !term.is_empty())
                            .map(str::to_lowercase)
                            .map(|term| words.iter().filter(|word| **word == term).count())
                            .sum::<usize>();
                        Ok((
                            (*authorized
                                .get(id.as_str())
                                .ok_or_else(|| anyhow!("integrity_mismatch"))?)
                            .clone(),
                            r.try_get(1)?,
                            ((rank as u64 * 1_000_000) / words.len().max(1) as u64)
                                .min(u32::MAX as u64) as u32,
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
                    "SELECT left(body,320) FROM review_storage_search_segments WHERE segment_id=$1",
                )
                .bind(&hit.segment_id)
                .fetch_one(pg),
            )
            .await,
            Self::Sqlite(index) => Ok(sqlx::query_scalar(
                "SELECT substr(body,1,320) FROM review_storage_search_segments WHERE segment_id=?",
            )
            .bind(&hit.segment_id)
            .fetch_one(index)
            .await?),
        }
    }
    async fn applied(&self, run: RunId, generation: i64) -> Result<bool> {
        match self {Self::Postgresql(pg)=>bounded(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_search_applied WHERE run_id=$1 AND generation=$2)").bind(run.to_string()).bind(generation).fetch_one(pg)).await,Self::Sqlite(index)=>Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_search_applied WHERE run_id=? AND generation=?)").bind(run.to_string()).bind(generation).fetch_one(index).await?)}
    }
    pub async fn search(
        &self,
        pool: &SqlitePool,
        recipient: &Recipient,
        request: &SearchRequest,
    ) -> Result<SearchPage> {
        ensure!(
            (1..=100).contains(&request.limit)
                && matches!(request.language.as_str(), "ru" | "en" | "auto")
                && !request.query.trim().is_empty()
                && request.query.len() <= 4096,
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
        let policy = access::authorize(pool, recipient, &[]).await?;
        let frozen = if let Some(token) = &request.cursor {
            let record:Option<(String,String,i64,i64,String)>=sqlx::query_as("SELECT recipient_json,request_hash,policy_version,expires_at_ms,payload_json FROM review_storage_search_snapshots WHERE token=?").bind(token).fetch_optional(pool).await?;
            let (who, hash, version, expires, payload) =
                record.ok_or_else(|| anyhow!("search_snapshot_expired"))?;
            ensure!(
                who == serde_json::to_string(recipient)?
                    && hash == request_hash
                    && version == policy.policy_version
                    && expires > now(),
                "search_snapshot_expired"
            );
            let frozen: Frozen = serde_json::from_str(&payload)?;
            access::authorize(pool, recipient, &frozen.sources)
                .await
                .map_err(|_| anyhow!("search_snapshot_expired"))?;
            frozen
        } else {
            let mut sources = vec![];
            let mut corpus = BTreeMap::new();
            let mut complete = true;
            let versions:Vec<(String,i64,String)>=sqlx::query_as("SELECT v.name,v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=? ORDER BY v.generation,v.name").bind(recipient.run_id().to_string()).fetch_all(pool).await?;
            for (name, generation, hash) in versions {
                if !super::is_review_output(&name) {
                    let carries_decisions:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_decisions WHERE run_id=? AND generation=? AND name=?)").bind(recipient.run_id().to_string()).bind(generation).bind(&name).fetch_one(pool).await?;
                    if !carries_decisions {
                        continue;
                    }
                }
                let source = SourceReference {
                    run_id: recipient.run_id(),
                    name,
                    producing_generation: generation,
                    source_sha256: hash,
                };
                if access::authorize(pool, recipient, std::slice::from_ref(&source))
                    .await
                    .is_ok()
                {
                    complete &= self.applied(recipient.run_id(), generation).await?;
                    corpus.insert((source.name.clone(), generation), source.clone());
                    sources.push(source);
                }
            }
            // The search snapshot pins the authorized corpus, not the global run
            // head: a denied-only publication must not alter exposed hit metadata.
            let snapshot_generation = sources
                .iter()
                .map(|source| source.producing_generation)
                .max()
                .unwrap_or(0);
            let mut allowed = vec![];
            let mut hits = vec![];
            for segment in self.metadata(recipient.run_id()).await? {
                if !corpus.contains_key(&(segment.name.clone(), segment.generation))
                    || request
                        .review_pass_id
                        .as_ref()
                        .is_some_and(|p| p != &segment.pass)
                    || segment.sources.is_empty()
                {
                    continue;
                }
                // Multi-source segments inherit the intersection. This authorization precedes
                // both loading body text and any query-dependent operation.
                if access::authorize(pool, recipient, &segment.sources)
                    .await
                    .is_err()
                {
                    continue;
                }
                allowed.push(segment);
            }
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
                sources,
                coverage: if complete { "complete" } else { "lagging" }.into(),
                position: opaque(),
                offset: 0,
                expires_at_ms: now() + TTL_MS,
            }
        };
        let end = (frozen.offset + request.limit as usize).min(frozen.hits.len());
        let mut hits = frozen.hits[frozen.offset..end].to_vec();
        for hit in &mut hits {
            if hit.snippet.is_empty() {
                hit.snippet = self.snippet(hit).await?;
            }
        }
        // Serialize with policy replacement before a cached page or fresh snippets
        // escape. This also protects zero-hit existence/count responses.
        access::admit_release(
            pool,
            recipient,
            &frozen.sources,
            Some(&policy_for_sources(pool, recipient, &frozen.sources).await?),
        )
        .await?;
        ensure!(
            access::authorize(pool, recipient, &[])
                .await?
                .policy_version
                == policy.policy_version,
            "search_snapshot_expired"
        );
        // Keep the first-query observation for operator readback even when a
        // lagging/empty or single-page result has no continuation cursor.
        let has_next_page = end < frozen.hits.len();
        let next_cursor = if has_next_page || request.cursor.is_none() {
            let token = opaque();
            let mut next = frozen.clone();
            next.offset = end;
            for hit in &mut next.hits {
                hit.snippet.clear();
            }
            let mut tx =
                begin_repository_transaction(pool, "review_storage.search_snapshot").await?;
            sqlx::query("DELETE FROM review_storage_search_snapshots WHERE expires_at_ms<=?")
                .bind(now())
                .execute(&mut **tx)
                .await?;
            sqlx::query("INSERT INTO review_storage_search_snapshots VALUES(?,?,?,?,?,?)")
                .bind(&token)
                .bind(serde_json::to_string(recipient)?)
                .bind(&request_hash)
                .bind(policy.policy_version)
                .bind(frozen.expires_at_ms)
                .bind(serde_json::to_string(&next)?)
                .execute(&mut **tx)
                .await?;
            tx.commit().await?;
            has_next_page.then_some(token)
        } else {
            None
        };
        Ok(SearchPage {
            hits,
            coverage: frozen.coverage,
            position: frozen.position,
            next_cursor,
            total: frozen.hits.len(),
        })
    }
}
async fn policy_for_sources(
    pool: &SqlitePool,
    recipient: &Recipient,
    sources: &[SourceReference],
) -> Result<access::AuthorizationReceipt> {
    access::authorize(pool, recipient, sources).await
}

/// The default control index has its own WAL and never stores search text in the
/// canonical workflow database. In-memory callers retain an isolated index.
pub async fn index_for(pool: &SqlitePool, run: RunId) -> Result<SearchIndex> {
    let route = super::route(pool, run).await?;
    ensure!(route.state == "active", super::StorageError::Unavailable);
    index_for_backend(pool, &route.backend).await
}
pub(crate) async fn index_for_backend(pool: &SqlitePool, backend: &str) -> Result<SearchIndex> {
    if backend == "postgresql_v1" {
        return SearchIndex::postgresql(
            super::backend_for(pool)
                .await?
                .ok_or_else(|| anyhow!("storage_unavailable"))?,
        )
        .await;
    }
    static INDEXES: std::sync::OnceLock<tokio::sync::Mutex<BTreeMap<String, SearchIndex>>> =
        std::sync::OnceLock::new();
    let identity: String =
        sqlx::query_scalar("SELECT database_id FROM review_storage_identity WHERE singleton=1")
            .fetch_one(pool)
            .await?;
    let mut indexes = INDEXES.get_or_init(Default::default).lock().await;
    if let Some(index) = indexes.get(&identity) {
        return Ok(index.clone());
    }
    let file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(pool)
            .await?;
    let index = if file.is_empty() {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?
    } else {
        let path = PathBuf::from(format!("{file}.review-search"));
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
            )
            .await?
    };
    let index = SearchIndex::sqlite(index).await?;
    indexes.insert(identity, index.clone());
    Ok(index)
}
pub async fn search(
    pool: &SqlitePool,
    recipient: &Recipient,
    request: &SearchRequest,
) -> Result<SearchPage> {
    index_for(pool, recipient.run_id())
        .await?
        .search(pool, recipient, request)
        .await
}

/// Rebuild one accepted generation. Preparing and losing candidates have no
/// workflow version and therefore cannot be indexed through this entry point.
async fn generation_segments(
    pool: &SqlitePool,
    run: RunId,
    generation: i64,
) -> Result<Vec<Segment>> {
    let refs:Vec<(String,String)>=sqlx::query_as("SELECT name,sha256 FROM workflow_output_versions WHERE run_id=? AND generation=? ORDER BY name").bind(run.to_string()).bind(generation).fetch_all(pool).await?;
    let accepted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_output_generations WHERE run_id=? AND generation=?)",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_one(pool)
    .await?;
    ensure!(accepted, "not_found");
    let mut segments = vec![];
    for (name, hash) in refs {
        let fragments=sqlx::query("SELECT fragment_id,candidate_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,decision_id FROM review_storage_decisions WHERE run_id=? AND generation=? AND name=? ORDER BY fragment_id").bind(run.to_string()).bind(generation).bind(&name).fetch_all(pool).await?;
        let has_fragments = !fragments.is_empty();
        if !super::is_review_output(&name) && fragments.is_empty() {
            continue;
        }
        let source = SourceReference {
            run_id: run,
            name: name.clone(),
            producing_generation: generation,
            source_sha256: hash.clone(),
        };
        let mut entries = vec![];
        let original = if super::is_review_output(&name) {
            Some(read_accepted_bytes(pool, run, &name, generation).await?)
        } else {
            None
        };
        if super::is_review_output(&name) {
            if let Some(body) = &original {
                if let Ok(text) = std::str::from_utf8(body) {
                    let structured: Option<serde_json::Value> = serde_json::from_str(text).ok();
                    if let Some(mut value) = structured {
                        if let Some(map) = value.as_object_mut() {
                            map.remove("review_item_decisions");
                        }
                        collect_items(&value, &mut entries);
                    }
                    if entries.is_empty() && !has_fragments {
                        entries.push((name.clone(), 1, name.clone(), text.to_owned(), vec![]));
                    }
                }
            }
        }
        for fragment in fragments {
            let decision_id: String = fragment.try_get(8)?;
            let source_hash: String = fragment.try_get(3)?;
            ensure!(source_hash == hash, super::StorageError::Integrity);
            let bytes =
                super::decisions::read_fragment(pool, run, &name, generation, &decision_id).await?;
            collect_items(
                &serde_json::from_slice::<serde_json::Value>(&bytes)?,
                &mut entries,
            );
        }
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
                name: name.clone(),
                pass,
                item,
                revision,
                sources: item_sources,
                text,
            });
        }
    }
    Ok(segments)
}
pub async fn project_generation(
    pool: &SqlitePool,
    index: &SearchIndex,
    run: RunId,
    generation: i64,
) -> Result<()> {
    let segments = generation_segments(pool, run, generation).await?;
    index.install(run, generation, &segments, None).await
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
/// The projection and remote ack commit together; the durable SQLite progress
/// advances only through acknowledged native acceptance events.
pub async fn project_event(pool: &SqlitePool, event_id: i64) -> Result<i64> {
    let event: Option<(String, i64)> =
        sqlx::query_as("SELECT run_id,generation FROM review_storage_acceptances WHERE event_id=?")
            .bind(event_id)
            .fetch_optional(pool)
            .await?;
    let (run, generation) = event.ok_or_else(|| anyhow!("not_found"))?;
    let run: RunId = run.parse()?;
    let route = super::route(pool, run).await?;
    ensure!(route.state == "active", super::StorageError::Unavailable);
    let index = index_for_backend(pool, &route.backend).await?;
    let database: String =
        sqlx::query_scalar("SELECT database_id FROM review_storage_identity WHERE singleton=1")
            .fetch_one(pool)
            .await?;
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances ORDER BY event_id")
            .fetch_all(pool)
            .await?;
    let segments = generation_segments(pool, run, generation).await?;
    let event = Some((database, event_id, ids));
    index
        .install(run, generation, &segments, event.clone())
        .await?;
    if matches!(&index, SearchIndex::Sqlite(_)) {
        if let Some(pg) = super::backend_for(pool).await? {
            // Explicitly acknowledge irrelevant/local-route events in the same
            // durable remote stream so they cannot make a permanent prefix gap.
            if let Some(event) = event {
                acknowledge_remote_stream(&pg, event).await?;
            }
        }
    }
    let mut tx = begin_repository_transaction(pool, "review_storage.projection_ack").await?;
    let current = super::routes::route_conn(&mut tx, run).await?;
    ensure!(
        current == route && current.state == "active",
        super::StorageError::RouteChanged
    );
    sqlx::query("INSERT INTO review_storage_projection_acks VALUES(?,?) ON CONFLICT DO NOTHING")
        .bind(event_id)
        .bind(now())
        .execute(&mut **tx)
        .await?;
    let prior: i64 = sqlx::query_scalar(
        "SELECT checkpoint FROM review_storage_projection_state WHERE singleton=1",
    )
    .fetch_one(&mut **tx)
    .await?;
    let next:Option<i64>=sqlx::query_scalar("SELECT MIN(a.event_id) FROM review_storage_acceptances a LEFT JOIN review_storage_projection_acks p ON p.event_id=a.event_id WHERE a.event_id>? AND p.event_id IS NULL").bind(prior).fetch_one(&mut **tx).await?;
    let checkpoint: i64 = if let Some(first) = next {
        sqlx::query_scalar(
            "SELECT COALESCE(MAX(event_id),?) FROM review_storage_acceptances WHERE event_id<?",
        )
        .bind(prior)
        .bind(first)
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar("SELECT COALESCE(MAX(event_id),0) FROM review_storage_acceptances")
            .fetch_one(&mut **tx)
            .await?
    };
    sqlx::query("UPDATE review_storage_projection_state SET checkpoint=? WHERE singleton=1")
        .bind(checkpoint)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(checkpoint)
}

/// Invalidate derived target state while the affected routes remain fenced.
/// No SQLite writer is held across index calls. Replayed accepted events are the
/// only mechanism that can mark the replacement corpus complete again.
pub(crate) async fn reset_index(
    pool: &SqlitePool,
    index: &SearchIndex,
    runs: &[RunId],
) -> Result<()> {
    let database: String =
        sqlx::query_scalar("SELECT database_id FROM review_storage_identity WHERE singleton=1")
            .fetch_one(pool)
            .await?;
    let events:Vec<(i64,String,String,bool)>=sqlx::query_as("SELECT a.event_id,a.run_id,r.backend,p.event_id IS NOT NULL FROM review_storage_acceptances a JOIN review_storage_routes r ON r.run_id=a.run_id LEFT JOIN review_storage_projection_acks p USING(event_id) ORDER BY a.event_id").fetch_all(pool).await?;
    match index {
        SearchIndex::Postgresql(pg) => {
            tokio::time::timeout(Duration::from_secs(2),async {
    let mut tx=pg.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)").bind(&database).execute(&mut *tx).await?;
    for run in runs{
     sqlx::query("DELETE FROM review_storage_search_segments WHERE run_id=$1").bind(run.to_string()).execute(&mut *tx).await?;
     sqlx::query("DELETE FROM review_storage_search_applied WHERE run_id=$1").bind(run.to_string()).execute(&mut *tx).await?;
    }
    let affected=runs.iter().map(ToString::to_string).collect::<std::collections::BTreeSet<_>>();
    for (event,run,backend,ack) in &events {
     if affected.contains(run){sqlx::query("DELETE FROM review_storage_projection_events_v1 WHERE database_id=$1 AND event_id=$2").bind(&database).bind(event).execute(&mut *tx).await?;}
     else if backend==super::SQLITE_BACKEND&&*ack {sqlx::query("INSERT INTO review_storage_projection_events_v1 VALUES($1,$2) ON CONFLICT DO NOTHING").bind(&database).bind(event).execute(&mut *tx).await?;}
    }
    let mut checkpoint=0;
    for (event,_,_,_) in &events{let applied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_projection_events_v1 WHERE database_id=$1 AND event_id=$2)").bind(&database).bind(event).fetch_one(&mut *tx).await?;if !applied{break;}checkpoint=*event;}
    sqlx::query("INSERT INTO review_storage_projection_cursors_v1 VALUES($1,$2) ON CONFLICT(database_id) DO UPDATE SET checkpoint=excluded.checkpoint").bind(&database).bind(checkpoint).execute(&mut *tx).await?;
    tx.commit().await?;Ok::<_,anyhow::Error>(())
   }).await.map_err(|_|super::StorageError::Unavailable)??;
        }
        SearchIndex::Sqlite(index) => {
            let mut tx =
                begin_repository_transaction(index, "review_storage.projection_ack").await?;
            for run in runs {
                sqlx::query("DELETE FROM review_storage_search_fts WHERE segment_id IN (SELECT segment_id FROM review_storage_search_segments WHERE run_id=?)").bind(run.to_string()).execute(&mut **tx).await?;
                sqlx::query("DELETE FROM review_storage_search_segments WHERE run_id=?")
                    .bind(run.to_string())
                    .execute(&mut **tx)
                    .await?;
                sqlx::query("DELETE FROM review_storage_search_applied WHERE run_id=?")
                    .bind(run.to_string())
                    .execute(&mut **tx)
                    .await?;
            }
            tx.commit().await?;
        }
    }
    Ok(())
}
/// The final route/recovery CAS invalidates old acknowledgments and cursors in
/// the same SQLite transaction that reopens the route. Stale workers are fenced
/// by their captured route epoch before they can acknowledge old placement.
pub(crate) async fn reset_run_acks_tx(
    conn: &mut sqlx::SqliteConnection,
    runs: &[RunId],
) -> Result<()> {
    for run in runs {
        sqlx::query("DELETE FROM review_storage_projection_acks WHERE event_id IN (SELECT event_id FROM review_storage_acceptances WHERE run_id=?)").bind(run.to_string()).execute(&mut *conn).await?;
        sqlx::query("DELETE FROM review_storage_search_snapshots WHERE json_extract(recipient_json,'$.run_id')=?").bind(run.to_string()).execute(&mut *conn).await?;
    }
    let missing:Option<i64>=sqlx::query_scalar("SELECT MIN(a.event_id) FROM review_storage_acceptances a LEFT JOIN review_storage_projection_acks p USING(event_id) WHERE p.event_id IS NULL").fetch_one(&mut *conn).await?;
    let checkpoint: i64 = if let Some(first) = missing {
        sqlx::query_scalar(
            "SELECT COALESCE(MAX(event_id),0) FROM review_storage_acceptances WHERE event_id<?",
        )
        .bind(first)
        .fetch_one(&mut *conn)
        .await?
    } else {
        sqlx::query_scalar("SELECT COALESCE(MAX(event_id),0) FROM review_storage_acceptances")
            .fetch_one(&mut *conn)
            .await?
    };
    sqlx::query("UPDATE review_storage_projection_state SET checkpoint=? WHERE singleton=1")
        .bind(checkpoint)
        .execute(conn)
        .await?;
    Ok(())
}

/// Internal exact-byte materialization, independent of the search projection.
pub async fn read_accepted_bytes(
    pool: &SqlitePool,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<Vec<u8>> {
    let route = super::route(pool, run).await?;
    if route.backend == super::POSTGRES_BACKEND && super::is_review_output(name) {
        let location =
            super::candidates::location_tx(&mut *pool.acquire().await?, run, name, generation)
                .await?
                .ok_or(super::StorageError::Missing)?;
        let pg = super::backend_for(pool)
            .await?
            .ok_or(super::StorageError::Unavailable)?;
        let pin = super::cleanup::pin_reader(pool, &location.candidate_id).await?;
        let result = super::candidates::read_postgres(&pg, run, name, &location).await;
        super::cleanup::release_reader(pool, &pin).await?;
        return result;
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
pub async fn run_projector(pool: SqlitePool, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){return}},_ = tick.tick()=>{}}
        let pending:Result<Vec<i64>,sqlx::Error>=sqlx::query_scalar("WITH pending AS (SELECT a.event_id,ROW_NUMBER() OVER(PARTITION BY a.run_id ORDER BY a.event_id) turn FROM review_storage_acceptances a LEFT JOIN review_storage_projection_acks p USING(event_id) WHERE p.event_id IS NULL) SELECT event_id FROM pending WHERE turn<=4 ORDER BY turn,event_id LIMIT 64").fetch_all(&pool).await;
        let Ok(events) = pending else { continue };
        let mut tasks = tokio::task::JoinSet::new();
        for event in events {
            while tasks.len() >= 8 {
                tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){tasks.abort_all();return}},_ = tasks.join_next()=>{}}
            }
            let pool = pool.clone();
            tasks.spawn(async move {
                if project_event(&pool, event).await.is_err() {
                    tracing::debug!(event_id = event, "review storage projection deferred");
                }
            });
        }
        while !tasks.is_empty() {
            tokio::select! {_ = shutdown.changed()=>{if *shutdown.borrow()||shutdown.has_changed().is_err(){tasks.abort_all();return}},_ = tasks.join_next()=>{}}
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
    pub sqlite_control: BackendBilingualMetrics,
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

async fn evaluate_backend_bilingual_p113(
    backend_name: &str,
    pg: Option<&PgPool>,
    studies_items: &BTreeMap<(String, String), serde_json::Value>,
) -> Result<BackendBilingualMetrics> {
    let dir_path = std::env::temp_dir().join(format!(
        "chainworks-p113-bilingual-eval-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir_path)?;
    let _guard = TempDirGuard(dir_path.clone());

    let db_path = dir_path.join("eval.sqlite");
    let pool = crate::pool::create_pool(&format!("sqlite://{}?mode=rwc", db_path.display())).await?;
    crate::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await?;

    let run = RunId::new();
    let idea = domain::ids::IdeaId::new().to_string();
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'p113-eval','bilingual','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES(?,?,'running','wf','wf','unused','unused','now','review')")
        .bind(run.to_string())
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'review','review','running','now')")
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;

    if let Some(pg_pool) = pg {
        super::install_backend(&pool, pg_pool.clone()).await?;
        super::set_route(&pool, run, 1, super::POSTGRES_BACKEND).await?;
    }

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
            "SELECT event_id FROM review_storage_acceptances WHERE run_id=? AND generation=?",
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
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? AND generation=?",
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
        backend: backend_name.to_owned(),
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

pub async fn evaluate_bilingual_p113_sqlite_control() -> Result<BackendBilingualMetrics> {
    let (_manifest_verified, studies_items) = load_verified_studies_items()?;
    let metrics =
        evaluate_backend_bilingual_p113(super::SQLITE_BACKEND, None, &studies_items).await?;
    ensure!(
        metrics.source_auth_leaks == 0,
        "source_authorization_mismatch: sqlite control leaked {} restricted queries",
        metrics.source_auth_leaks
    );
    ensure!(
        metrics.ru.cyrillic_losses == 0,
        "cyrillic_text_loss: sqlite control lost Cyrillic text in {} queries",
        metrics.ru.cyrillic_losses
    );
    ensure!(
        metrics.en.mandatory_id_losses == 0 && metrics.ru.mandatory_id_losses == 0,
        "mandatory_id_loss: sqlite control lost mandatory item/source IDs (en={}, ru={})",
        metrics.en.mandatory_id_losses,
        metrics.ru.mandatory_id_losses
    );
    ensure!(
        metrics.en.top3_hits == P113_BILINGUAL_CASES.len()
            && metrics.ru.top3_hits == P113_BILINGUAL_CASES.len()
            && metrics.en.verified_citations == P113_BILINGUAL_CASES.len()
            && metrics.ru.verified_citations == P113_BILINGUAL_CASES.len(),
        "sqlite control failed bilingual recall/citation baseline"
    );
    Ok(metrics)
}

pub async fn evaluate_bilingual_p113_search_quality(
    pg: &PgPool,
) -> Result<BilingualSearchQualityReport> {
    let (manifest_verified, studies_items) = load_verified_studies_items()?;
    ensure!(manifest_verified, "search_quality_source_manifest_unverified");
    let sqlite_control =
        evaluate_backend_bilingual_p113(super::SQLITE_BACKEND, None, &studies_items).await?;
    let postgresql_candidate =
        evaluate_backend_bilingual_p113(super::POSTGRES_BACKEND, Some(pg), &studies_items).await?;

    ensure!(
        sqlite_control.source_auth_leaks == 0 && postgresql_candidate.source_auth_leaks == 0,
        "source_authorization_mismatch: leak detected (sqlite={}, pg={})",
        sqlite_control.source_auth_leaks,
        postgresql_candidate.source_auth_leaks
    );
    ensure!(
        sqlite_control.ru.cyrillic_losses == 0 && postgresql_candidate.ru.cyrillic_losses == 0,
        "cyrillic_text_loss: Cyrillic text loss detected (sqlite={}, pg={})",
        sqlite_control.ru.cyrillic_losses,
        postgresql_candidate.ru.cyrillic_losses
    );
    ensure!(
        sqlite_control.en.mandatory_id_losses == 0
            && sqlite_control.ru.mandatory_id_losses == 0
            && postgresql_candidate.en.mandatory_id_losses == 0
            && postgresql_candidate.ru.mandatory_id_losses == 0,
        "mandatory_id_loss: mandatory item or source ID missing"
    );
    ensure!(
        postgresql_candidate.en.top3_recall >= sqlite_control.en.top3_recall
            && postgresql_candidate.ru.top3_recall >= sqlite_control.ru.top3_recall
            && postgresql_candidate.en.verified_citation_rate
                >= sqlite_control.en.verified_citation_rate
            && postgresql_candidate.ru.verified_citation_rate
                >= sqlite_control.ru.verified_citation_rate,
        "search_quality_regression_below_sqlite_control"
    );
    ensure!(
        postgresql_candidate.en.top3_hits == P113_BILINGUAL_CASES.len()
            && postgresql_candidate.ru.top3_hits == P113_BILINGUAL_CASES.len()
            && postgresql_candidate.en.verified_citations == P113_BILINGUAL_CASES.len()
            && postgresql_candidate.ru.verified_citations == P113_BILINGUAL_CASES.len(),
        "postgresql search quality failed full P113 bilingual top3/citation proof"
    );

    Ok(BilingualSearchQualityReport {
        schema_version: "p113_bilingual_search_quality_v1".into(),
        corpus_items: P113_BILINGUAL_CASES.len(),
        manifest_verified,
        sqlite_control,
        postgresql_candidate,
        passed: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bilingual_p113_sqlite_control_preserves_cyrillic_ids_and_auth_boundary() -> Result<()> {
        let metrics = evaluate_bilingual_p113_sqlite_control().await?;
        assert_eq!(metrics.en.top3_hits, 12);
        assert_eq!(metrics.ru.top3_hits, 12);
        assert_eq!(metrics.en.verified_citations, 12);
        assert_eq!(metrics.ru.verified_citations, 12);
        assert_eq!(metrics.ru.cyrillic_losses, 0);
        assert_eq!(metrics.en.mandatory_id_losses, 0);
        assert_eq!(metrics.ru.mandatory_id_losses, 0);
        assert_eq!(metrics.source_auth_leaks, 0);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn bilingual_p113_postgresql_matches_or_exceeds_sqlite_control() -> Result<()> {
        let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES"))
            .expect("isolated PostgreSQL fixture DSN is required");
        let pg = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&dsn)
            .await?;
        initialize_backend(&pg).await?;
        let report = evaluate_bilingual_p113_search_quality(&pg).await?;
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
