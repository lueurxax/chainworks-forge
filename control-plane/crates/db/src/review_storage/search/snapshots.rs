//! Bounded immutable corpus retention. Replaying a continuation only reads its
//! corpus; its successor is an idempotent compact row, never another corpus.
use super::*;
use crate::repos::review_source_access as execution_access;
use crate::{review_storage as storage, session_store};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

mod postgres;

const RECIPIENT_COUNT: i64 = 128;
const GLOBAL_COUNT: i64 = 2048;
const RECIPIENT_BYTES: i64 = 8 * 1024 * 1024;
const GLOBAL_BYTES: i64 = 64 * 1024 * 1024;
static ACTIVE: OnceLock<Mutex<BTreeMap<String, usize>>> = OnceLock::new();
static WORK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
pub(super) const MAX_CORPUS: usize = 4096;

pub(super) struct Scope {
    store: Arc<session_store::Store>,
    pub(super) route: storage::Route,
}


pub(super) type Access<'a> = &'a Scope;

fn owner(pool: &PgPool) -> Result<Arc<session_store::Store>> {
    session_store::get(pool).ok_or_else(|| storage::StorageError::Unavailable.into())
}

/// Retention can proceed while a writer is preparing its changes. If a
/// control commit crosses an optimistic read, repeat that read once under
/// the publication barrier. The original deadline covers both attempts.
/// Final delivery always performs independent authorization in admit().
async fn confirmed_read<T, F: std::future::Future<Output = Result<T>>>(
    store: &session_store::Store,
    read: impl Fn() -> F,
) -> Result<T> {
    use session_store::authority::native::require_confirmed;
    tokio::time::timeout(storage::REMOTE_DEADLINE, async {
        let frontier = store.execution_confirmed();
        if require_confirmed(store).is_ok() {
            let error = match read().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let transient = matches!(
                error.downcast_ref::<storage::StorageError>(),
                Some(storage::StorageError::Unavailable)
            ) || matches!(
                error.downcast_ref::<execution_access::AccessError>(),
                Some(execution_access::AccessError::StaleAuthorization)
            );
            if !transient
                || (require_confirmed(store).is_ok() && store.execution_confirmed() == frontier)
            {
                return Err(error);
            }
        }
        let _guard = store.publication_read().await;
        require_confirmed(store).map_err(|_| storage::StorageError::Unavailable)?;
        read().await
    })
    .await
    .map_err(|_| storage::StorageError::Unavailable)?
}

async fn placement(store: &session_store::Store, run: RunId) -> Result<(storage::Route, i64)> {
    session_store::authority::native::require_confirmed(store)
        .map_err(|_| storage::StorageError::Unavailable)?;
    let (route,version):(String,i64)=storage::bounded(sqlx::query_as(
        "SELECT r.facts::TEXT,(p.facts->>'version')::BIGINT FROM public.session_stores s
         JOIN public.execution_frontiers f USING(store_id)
         JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='review_storage_routes'
            AND r.identity=$4 AND r.facts->>'run_id'=r.identity
         JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='review_source_access_policies'
            AND p.identity=r.identity AND p.facts->>'run_id'=p.identity
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
           AND CURRENT_SETTING('synchronous_commit')='on'
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')")
        .bind(&store.id).bind(&store.digest).bind(store.execution_confirmed()).bind(run.to_string())
        .fetch_one(&store.pg)).await?;
    Ok((serde_json::from_str(&route)?, version))
}

pub(super) async fn route(pool: &PgPool, run: RunId) -> Result<storage::Route> {
    let store = owner(pool)?;
    Ok(confirmed_read(&store, || placement(&store, run)).await?.0)
}

pub(super) async fn admitted(pool: &PgPool, revision: i64) -> Result<bool> {
    let store = owner(pool)?;
    admitted_owner(&store,revision).await
}

pub(super) async fn admitted_owner(store: &session_store::Store, revision: i64) -> Result<bool> {
    storage::bounded(
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards a
             JOIN public.publication_guards d ON d.store_id=a.store_id AND d.identity=a.identity
                 AND d.relation='control_review_storage_admission' AND d.facts @> a.facts
             WHERE a.store_id=$1 AND a.relation='review_storage_admission' AND a.identity='1'
             AND a.facts=JSONB_BUILD_OBJECT('singleton',1,'revision',$2::BIGINT,'search_enabled',1))",
        )
        .bind(&store.id)
        .bind(revision)
        .fetch_one(&store.pg),
    )
    .await
}

pub(super) async fn preflight(
    access: Access<'_>,
    recipient: &Recipient,
    roots: &[SourceReference],
) -> Result<execution_access::AuthorizationReceipt> {
    confirmed_read(&access.store, || {
        execution_access::authorize_postgres(&access.store, recipient, roots)
    }).await
}

/// A policy denial hides the whole candidate. A lost execution snapshot
/// cannot be reported as a successful search of a smaller corpus.
pub(super) async fn allowed(
    access: Access<'_>,
    recipient: &Recipient,
    groups: &[&[SourceReference]],
    version: i64,
) -> Result<Vec<bool>> {
    let mut visible = Vec::with_capacity(groups.len());
    let scope = access;
            use execution_access::search_postgres::{visible_groups, PREFLIGHT_GROUPS};
            for chunk in groups.chunks(PREFLIGHT_GROUPS) {
                let checked = confirmed_read(&scope.store, || {
                    visible_groups(&scope.store, recipient, chunk, version)
                })
                .await?;
                ensure!(checked.len() == chunk.len(), storage::StorageError::Integrity);
                visible.extend(checked);
            }
    Ok(visible)
}

pub(super) async fn scope(pool: &PgPool, run: RunId) -> Result<Scope> {
    bound_scope(owner(pool)?,run).await
}

pub(super) async fn bound_scope(store: Arc<session_store::Store>, run: RunId) -> Result<Scope> {
    let route = confirmed_read(&store, || placement(&store, run)).await?.0;
    ensure!(route.state == "active", storage::StorageError::Unavailable);
    Ok(Scope { store, route })
}

/// Read versions and decision membership from one statement snapshot. Apply
/// the original limit before filtering by output name or recipient.
pub(super) async fn versions(
    access: Access<'_>,
    run: RunId,
) -> Result<Vec<(String, i64, String, bool)>> {
    let scope = access;
            let store = &scope.store;
            return storage::bounded(
                sqlx::query_as(
                    "SELECT v.name,v.generation,v.sha256,EXISTS(
                     SELECT 1 FROM public.publication_decisions d
                     WHERE d.store_id=v.store_id AND d.run_id=v.run_id
                       AND d.generation=v.generation AND d.name=v.name)
                 FROM public.workflow_output_versions v
                 JOIN public.session_stores s USING(store_id)
                 JOIN public.execution_frontiers f USING(store_id)
                 WHERE v.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
                   AND v.run_id=$4
                 ORDER BY v.generation,v.name COLLATE \"C\" LIMIT 16385",
                )
                .bind(&store.id)
                .bind(&store.digest)
                .bind(store.execution_confirmed())
                .bind(run.to_string())
                .fetch_all(&store.pg),
            )
            .await;
}
pub(super) async fn invalidate(pool: &PgPool, runs: &[RunId]) -> Result<()> {
    let store = owner(pool)?;
    postgres::invalidate(&store, runs).await
}

/// Rollout readback exposes only expiry, coverage and opaque position. An
/// old route or policy must not populate the operator's current readback.
pub async fn latest_snapshot_metadata(
    pool: &PgPool,
    run: RunId,
) -> Result<Option<(i64, String, String)>> {
    let store = owner(pool)?;
    let _guard = session_store::publication_read(pool)
        .await
        .ok_or(storage::StorageError::Unavailable)?;
    let (route, policy) = placement(&store, run).await?;
    if route.state != "active" {
        return Ok(None);
    }
    let metadata = postgres::latest(&store, run, route.epoch, policy).await?;
    if metadata.is_some() && placement(&store, run).await? != (route, policy) {
        return Ok(None);
    }
    Ok(metadata.filter(|(expires, _, _)| *expires > now()))
}

fn stripped(frozen: &Frozen) -> Result<(Frozen, String)> {
    let mut stored = frozen.clone();
    stored.offset = 0;
    for hit in &mut stored.hits {
        hit.snippet.clear();
    }
    let hash = corpus_hash(&stored)?;
    Ok((stored, hash))
}

fn corpus_hash(stored: &Frozen) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(&(
        &stored.hits,
        &stored.sources,
        &stored.coverage,
    ))?))
}

fn retained_bytes(stored: &Frozen, payload: &str, who: &str, request_hash: &str) -> Result<i64> {
    Ok(i64::try_from(
        payload.len() + who.len() + request_hash.len() + 256 + stored.hits.len() * 512,
    )?)
}

fn check_budget(
    (count, total, own_count, own_bytes): (i64, i64, i64, i64),
    bytes: i64,
) -> Result<()> {
    ensure!(
        count < GLOBAL_COUNT
            && own_count < RECIPIENT_COUNT
            && total + bytes <= GLOBAL_BYTES
            && own_bytes + bytes <= RECIPIENT_BYTES,
        "search_overloaded"
    );
    Ok(())
}

pub(super) struct Work {
    who: String,
    _permit: tokio::sync::SemaphorePermit<'static>,
}
impl Drop for Work {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.get_or_init(Default::default).lock() {
            if let Some(count) = active.get_mut(&self.who) {
                *count -= 1;
                if *count == 0 {
                    active.remove(&self.who);
                }
            }
        }
    }
}
pub(super) fn work(recipient: &Recipient) -> Result<Work> {
    let permit = WORK
        .try_acquire()
        .map_err(|_| anyhow!("search_overloaded"))?;
    let who = serde_json::to_string(recipient)?;
    let mut active = ACTIVE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| anyhow!("search_overloaded"))?;
    let count = active.entry(who.clone()).or_default();
    ensure!(*count < 2, "search_overloaded");
    *count += 1;
    Ok(Work {
        who,
        _permit: permit,
    })
}

pub(super) async fn load(
    access: Access<'_>,
    token: &str,
    who: &str,
    hash: &str,
    version: i64,
) -> Result<(String, Frozen)> {
    postgres::load(access, token, who, hash, version).await
}

/// Commit derived data before entering the P113 release barrier. Neither a
/// page nor a continuation is delivered unless that fresh check succeeds.
pub(super) async fn release(
    access: Access<'_>,
    recipient: &Recipient,
    request_hash: &str,
    version: i64,
    frozen: &mut Frozen,
    end: usize,
    existing: Option<&str>,
    admission: Option<i64>,
) -> Result<Option<String>> {
    let scope = access;
            let reservation = postgres::retain(
                scope,
                recipient,
                request_hash,
                version,
                frozen,
                end,
                existing,
            )
            .await?;
            let admitted = postgres::admit(scope, recipient, version, frozen, admission).await;
            if let Err(error) = admitted {
                reservation.discard_new(scope).await;
                return Err(error);
            }
            return Ok(reservation.next);
}
