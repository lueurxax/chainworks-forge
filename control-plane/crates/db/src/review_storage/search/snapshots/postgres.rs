//! Durable, expiring cursors in the PostgreSQL execution store.
use super::*;
use sqlx::{PgConnection, Postgres, Transaction};
use storage::StorageError;

async fn remote<T>(
    operation: &'static str,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let start = std::time::Instant::now();
    let reason = match tokio::time::timeout(storage::REMOTE_DEADLINE, work).await {
        Ok(Ok(value)) => return Ok(value),
        Ok(Err(error)) => match error.downcast_ref::<sqlx::Error>() {
            Some(err) => storage::failure_class(err),
            None => return Err(error),
        },
        Err(_) => "deadline",
    };
    tracing::warn!(target:"db::pool", operation, reason,
        elapsed_ms=start.elapsed().as_millis() as u64, "search snapshot failed");
    Err(StorageError::Unavailable.into())
}

async fn begin(store: &session_store::Store) -> Result<Transaction<'static, Postgres>> {
    let mut tx = store.pg.begin().await?;
    store.lock_pg(&mut tx).await?;
    Ok(tx)
}

// Serialize only this store's retention accounting. A separate statement
// after lock acquisition observes the previous transaction's committed usage.
async fn writer(store: &session_store::Store) -> Result<Transaction<'static, Postgres>> {
    let mut tx = begin(store).await?;
    sqlx::query("SELECT PG_ADVISORY_XACT_LOCK(HASHTEXTEXTENDED($1, 7732191))")
        .bind(&store.id)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Retention and optimistic graph preparation precede this barrier. Policy,
/// rollout and route changes take exclusive admission. A changed frontier
/// invalidates preparation before any page or continuation can be delivered.
pub(super) async fn admit(
    scope: &Scope,
    recipient: &Recipient,
    version: i64,
    frozen: &Frozen,
    admission: Option<i64>,
) -> Result<()> {
    let store = &scope.store;
    let revision = admission.filter(|value| *value >= 0);
    let route = serde_json::to_string(&scope.route)?;
    remote("admit", async {
        let mut ordered = false;
        let mut original = None;
        let (release, admitted) = loop {
            let mut attempt = execution_access::search_postgres::ReleaseAttempt::begin_page(
                store,
                ordered,
                original.as_ref().map(|_| recipient.run_id()),
            )
            .await?;
            let result = async {
                #[cfg(test)]
                use crate::review_storage::search::fts_release_tests::measure_graph as search_graph;
                #[cfg(not(test))]
                use execution_access::search_graph;
                let graph = search_graph(
                    &mut attempt.tx,
                    store,
                    attempt.frontier,
                    recipient,
                    &frozen.sources,
                )
                .await
                .map_err(|error| {
                    if error.is::<sqlx::Error>() {
                        error
                    } else {
                        anyhow!("search_snapshot_expired")
                    }
                })?;
                ensure!(
                    graph.receipt.policy_version == version,
                    "search_snapshot_expired"
                );
                let versions = serde_json::to_string(
                    &graph
                        .receipt
                        .sources
                        .iter()
                        .filter_map(|s| match s {
                            execution_access::SourceProvenance::WorkflowOutput { source } => {
                                Some(source)
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )?;
                Ok((
                    graph.idea,
                    serde_json::to_string(&graph.policy)?,
                    versions,
                    graph.receipt,
                ))
            }
            .await;
            let Some(mut release) = attempt.admit(result).await? else {
                ordered = true;
                continue;
            };
            ensure!(
                original
                    .as_ref()
                    .is_none_or(|value| value == &release.value),
                "search_snapshot_expired"
            );
            let (idea, policy, versions, _) = &release.value;
            let locked = sqlx::query_scalar::<_, bool>(include_str!("admit.sql"))
                .bind(&store.id)
                .bind(&store.digest)
                .bind(release.frontier)
                .bind(recipient.run_id().to_string())
                .bind(idea)
                .bind(policy)
                .bind(&route)
                .bind(revision)
                .bind(versions)
                .fetch_optional(&mut *release.tx)
                .await;
            if let Some(locked) = release.locked(locked, &mut original).await? {
                break locked;
            }
            ordered = true;
        };
        let admitted = admitted.ok_or_else(|| anyhow!("search_snapshot_expired"))?;
        ensure!(admitted, "search_quality_proof_required");
        release.commit().await.map_err(|error| {
            if error.is::<execution_access::AccessError>() {
                anyhow!("search_snapshot_expired")
            } else {
                error
            }
        })?;
        ensure!(frozen.expires_at_ms > now(), "search_snapshot_expired");
        Ok(())
    })
    .await
}

pub(super) async fn invalidate(store: &session_store::Store, runs: &[RunId]) -> Result<()> {
    remote("invalidate", async {
        let mut tx = writer(store).await?;
        let ids = runs.iter().map(ToString::to_string).collect::<Vec<_>>();
        sqlx::query(
            "DELETE FROM public.review_storage_search_snapshots
              WHERE store_id=$1 AND run_id=ANY($2)",
        )
        .bind(&store.id)
        .bind(ids)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    })
    .await
}

pub(super) async fn latest(
    store: &session_store::Store,
    run: RunId,
    epoch: i64,
    version: i64,
) -> Result<Option<(i64, String, String)>> {
    remote("latest", async {
        let mut tx = begin(store).await?;
        let metadata = sqlx::query_as(
            "SELECT expires_at_ms,payload_json::JSON->>'coverage',payload_json::JSON->>'position'
               FROM public.review_storage_search_snapshots
              WHERE store_id=$1 AND run_id=$2 AND route_epoch=$3
                AND policy_version=$4 AND expires_at_ms>$5
              ORDER BY expires_at_ms DESC,token DESC LIMIT 1",
        )
        .bind(&store.id)
        .bind(run.to_string())
        .bind(epoch)
        .bind(version)
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(metadata)
    })
    .await
}

pub(super) async fn load(
    scope: &Scope,
    token: &str,
    who: &str,
    hash: &str,
    version: i64,
) -> Result<(String, Frozen)> {
    let (corpus, expires, payload, expected_hash, offset): (String, i64, String, String, i64) =
        remote("load", async {
            let mut tx = begin(&scope.store).await?;
            let row = sqlx::query_as(
                "SELECT s.token,s.expires_at_ms,s.payload_json,s.corpus_hash,c.page_offset
                   FROM public.review_storage_search_continuations c
                   JOIN public.review_storage_search_snapshots s
                     ON s.store_id=c.store_id AND s.token=c.snapshot_token
                  WHERE c.store_id=$1 AND c.token=$2 AND s.run_id=$3 AND s.route_epoch=$4
                    AND s.recipient_json=$5 AND s.request_hash=$6 AND s.policy_version=$7
                    AND s.expires_at_ms>$8",
            )
            .bind(&scope.store.id)
            .bind(token)
            .bind(&scope.route.run_id)
            .bind(scope.route.epoch)
            .bind(who)
            .bind(hash)
            .bind(version)
            .bind(now())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| anyhow!("search_snapshot_expired"))?;
            tx.commit().await?;
            Ok(row)
        })
        .await?;
    let mut frozen: Frozen = serde_json::from_str(&payload).map_err(|_| StorageError::Integrity)?;
    ensure!(
        frozen.offset == 0
            && frozen.expires_at_ms == expires
            && frozen.hits.len() <= MAX_CORPUS
            && frozen.sources.len() <= 32768
            && frozen
                .hits
                .iter()
                .all(|hit| hit.snippet.is_empty() && hit.run_id == scope.route.run_id)
            && corpus_hash(&frozen)? == expected_hash,
        StorageError::Integrity
    );
    frozen.offset = usize::try_from(offset)?;
    ensure!(
        expires > now() && frozen.offset < frozen.hits.len(),
        "search_snapshot_expired"
    );
    Ok((corpus, frozen))
}

pub(super) struct Reservation {
    pub(super) next: Option<String>,
    created: Option<String>,
}

impl Reservation {
    // A racing policy change can prevent release after the remote commit.
    // Never delete a reused corpus. An interrupted discard is harmless: every
    // load checks version, route epoch and expiry before releasing anything.
    pub(super) async fn discard_new(self, scope: &Scope) {
        let Some(token) = self.created else { return };
        let _ = remote("discard", async {
            let mut tx = writer(&scope.store).await?;
            sqlx::query(
                "DELETE FROM public.review_storage_search_snapshots WHERE store_id=$1 AND token=$2",
            )
            .bind(&scope.store.id)
            .bind(token)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        })
        .await;
    }
}

pub(super) async fn retain(
    scope: &Scope,
    recipient: &Recipient,
    request_hash: &str,
    version: i64,
    frozen: &mut Frozen,
    end: usize,
    existing: Option<&str>,
) -> Result<Reservation> {
    let who = serde_json::to_string(recipient)?;
    let fresh = if existing.is_none() {
        Some(stripped(frozen)?)
    } else {
        None
    };
    remote("retain", async {
        let mut tx = writer(&scope.store).await?;
        let (corpus, created) = if let Some((stored, digest)) = fresh {
            retain_corpus(
                &mut tx,
                scope,
                &who,
                request_hash,
                version,
                frozen,
                stored,
                digest,
            )
            .await?
        } else {
            let token = existing.ok_or(StorageError::Integrity)?;
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.review_storage_search_snapshots
                  WHERE store_id=$1 AND token=$2 AND run_id=$3 AND route_epoch=$4
                    AND recipient_json=$5 AND request_hash=$6 AND policy_version=$7
                    AND expires_at_ms=$8 AND expires_at_ms>$9)",
            )
            .bind(&scope.store.id)
            .bind(token)
            .bind(&scope.route.run_id)
            .bind(scope.route.epoch)
            .bind(&who)
            .bind(request_hash)
            .bind(version)
            .bind(frozen.expires_at_ms)
            .bind(now())
            .fetch_one(&mut *tx)
            .await?;
            ensure!(valid, "search_snapshot_expired");
            (token.to_owned(), false)
        };
        let next = if end < frozen.hits.len() {
            let token = if existing.is_none() {
                corpus.clone()
            } else {
                opaque()
            };
            // The unique offset and the budget reservation for every possible
            // offset bound the number of cursors even across concurrent replays.
            let next: String = sqlx::query_scalar(
                "WITH added AS (
                    INSERT INTO public.review_storage_search_continuations
                        (store_id,token,snapshot_token,page_offset) VALUES($1,$2,$3,$4)
                    ON CONFLICT(store_id,snapshot_token,page_offset) DO NOTHING RETURNING token
                 )
                 SELECT token FROM added UNION ALL
                 SELECT token FROM public.review_storage_search_continuations
                  WHERE store_id=$1 AND snapshot_token=$3 AND page_offset=$4",
            )
            .bind(&scope.store.id)
            .bind(token)
            .bind(&corpus)
            .bind(i64::try_from(end)?)
            .fetch_one(&mut *tx)
            .await?;
            Some(next)
        } else {
            None
        };
        tx.commit().await?;
        Ok(Reservation {
            next,
            created: created.then_some(corpus),
        })
    })
    .await
}

async fn retain_corpus(
    conn: &mut PgConnection,
    scope: &Scope,
    who: &str,
    request_hash: &str,
    version: i64,
    frozen: &mut Frozen,
    stored: Frozen,
    digest: String,
) -> Result<(String, bool)> {
    let id = &scope.store.id;
    let recipient_hash = sha256_hex(who.as_bytes());
    sqlx::query("DELETE FROM public.review_storage_search_snapshots WHERE store_id=$1 AND expires_at_ms<=$2")
        .bind(id).bind(now()).execute(&mut *conn).await?;
    let reused: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT token,payload_json,expires_at_ms FROM public.review_storage_search_snapshots
          WHERE store_id=$1 AND run_id=$2 AND route_epoch=$3 AND recipient_hash=$4
            AND request_hash=$5 AND policy_version=$6 AND corpus_hash=$7 AND recipient_json=$8",
    )
    .bind(id)
    .bind(&scope.route.run_id)
    .bind(scope.route.epoch)
    .bind(&recipient_hash)
    .bind(request_hash)
    .bind(version)
    .bind(&digest)
    .bind(who)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((token, payload, expiry)) = reused {
        let original: Frozen =
            serde_json::from_str(&payload).map_err(|_| StorageError::Integrity)?;
        ensure!(
            original.expires_at_ms == expiry && corpus_hash(&original)? == digest,
            StorageError::Integrity
        );
        frozen.position = original.position;
        frozen.expires_at_ms = expiry;
        return Ok((token, false));
    }
    let payload = serde_json::to_string(&stored)?;
    let bytes = retained_bytes(&stored, &payload, who, request_hash)?;
    let usage = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(retained_bytes),0)::BIGINT,
                COUNT(*) FILTER (WHERE recipient_hash=$2),
                COALESCE(SUM(retained_bytes) FILTER (WHERE recipient_hash=$2),0)::BIGINT
           FROM public.review_storage_search_snapshots WHERE store_id=$1",
    )
    .bind(id)
    .bind(&recipient_hash)
    .fetch_one(&mut *conn)
    .await?;
    check_budget(usage, bytes)?;
    let token = opaque();
    sqlx::query(
        "INSERT INTO public.review_storage_search_snapshots
            (store_id,token,run_id,route_epoch,recipient_hash,recipient_json,request_hash,
             policy_version,corpus_hash,expires_at_ms,payload_json,retained_bytes)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
    )
    .bind(id)
    .bind(&token)
    .bind(&scope.route.run_id)
    .bind(scope.route.epoch)
    .bind(&recipient_hash)
    .bind(who)
    .bind(request_hash)
    .bind(version)
    .bind(digest)
    .bind(stored.expires_at_ms)
    .bind(payload)
    .bind(bytes)
    .execute(&mut *conn)
    .await?;
    Ok((token, true))
}
