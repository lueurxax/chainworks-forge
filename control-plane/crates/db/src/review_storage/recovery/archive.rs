//! An accepted placement is already a durable job. Retry schedules and
//! verified receipts belong to the same execution namespace. A worker never
//! holds a database transaction during external capture or file verification.
use super::{accepted::Acceptance, *};
use crate::session_store::{self, authority::native, Store};
use sqlx::{AssertSqlSafe, Postgres, Transaction};

pub(in crate::review_storage) async fn owner(pool: &PgPool) -> Result<Arc<Store>> {
    let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
    native::wait_confirmed(&store).await?;
    Ok(store)
}

pub(super) async fn remote<T>(work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(super::super::REMOTE_DEADLINE, work)
        .await
        .map_err(|_| StorageError::Unavailable)?
        .map_err(|e| {
            if e.is::<sqlx::Error>() {
                StorageError::Unavailable.into()
            } else {
                e
            }
        })
}

pub(super) async fn begin(store: &Store) -> Result<Transaction<'static, Postgres>> {
    // A concurrent COMMIT sets the same uncertainty marker as a lost reply.
    // Wait for that writer before borrowing a connection. A lost reply still
    // fails the second authority check once the writer has released admission.
    native::wait_confirmed(store).await?;
    let mut tx = store.pg.begin().await?;
    store.lock_pg(&mut tx).await?;
    Ok(tx)
}

async fn permitted(store: &Store) -> Result<(Transaction<'static, Postgres>, i64)> {
    let mut tx = begin(store).await?;
    let frontier = store.execution_confirmed();
    let (quarantined, busy): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'),
                EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_storage_backup_windows'
                AND facts->>'state' IN ('backup_freezing','capturing','verifying'))
         FROM public.execution_frontiers WHERE store_id=$1 AND applied_seq >= $2"
    ).bind(&store.id).bind(frontier).fetch_one(&mut *tx).await?;
    ensure!(!quarantined, "source_access_denied");
    ensure!(!busy, "review_storage_lifecycle_busy");
    native::require_confirmed(store)?;
    Ok((tx, frontier))
}

// Keep checkout, row locks and I/O outside admission. If a control writer
// already has priority, roll back and leave this event eligible for retry.
fn admit(store: &Store, frontier: i64) -> Result<tokio::sync::OwnedRwLockReadGuard<()>> {
    let guard = native::try_publication_read(store).ok_or(StorageError::Unavailable)?;
    native::require_confirmed(store)?;
    ensure!(
        store.execution_confirmed() == frontier,
        StorageError::Unavailable
    );
    Ok(guard)
}

// Checking the current placement also picks up accepted generations when a
// route is transferred. A mismatched receipt cannot hide a missing archive.
const PENDING: &str = "
    SELECT a.event_id, COALESCE(b.next_attempt_ms,0) AS retry_at
    FROM public.publication_acceptances a
    JOIN public.publication_guards r ON r.store_id=a.store_id AND r.relation='review_storage_routes'
        AND r.identity=a.run_id AND r.facts->>'backend'='postgresql_v1'
    LEFT JOIN public.review_storage_event_archives b ON b.store_id=a.store_id AND b.event_id=a.event_id
        AND b.run_id=a.run_id AND b.generation=a.generation AND b.candidate_id=a.candidate_id
        AND b.acceptance_hash=a.manifest_hash AND b.request_hash=a.request_hash
    WHERE a.store_id=$1 AND b.verified_at_ms IS NULL AND (
        EXISTS (SELECT 1 FROM public.publication_locations l WHERE l.store_id=a.store_id
            AND l.run_id=a.run_id AND l.generation=a.generation AND l.candidate_id=a.candidate_id)
        OR EXISTS (SELECT 1 FROM public.publication_decisions d WHERE d.store_id=a.store_id
            AND d.run_id=a.run_id AND d.generation=a.generation AND d.candidate_id=a.candidate_id))";

pub(in crate::review_storage) async fn due(
    store: &Store,
    time: i64,
    limit: i64,
) -> Result<Vec<i64>> {
    remote(async {
        let mut tx = begin(store).await?;
        let sql = format!("SELECT event_id FROM ({PENDING}) p WHERE retry_at <= $2 ORDER BY retry_at,event_id LIMIT $3");
        let jobs = sqlx::query_scalar(AssertSqlSafe(sql.as_str()))
            .bind(&store.id).bind(time).bind(limit).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(jobs)
    }).await
}

pub(super) async fn frontier(store: &Store) -> Result<i64> {
    remote(async {
        let mut tx = begin(store).await?;
        let sql = format!(
            "WITH gap AS (SELECT MIN(event_id) AS first_id FROM ({PENDING}) p)
            SELECT COALESCE(MAX(a.event_id),0) FROM public.publication_acceptances a CROSS JOIN gap
            WHERE a.store_id=$1 AND (gap.first_id IS NULL OR a.event_id<gap.first_id)"
        );
        let result = sqlx::query_scalar(AssertSqlSafe(sql.as_str()))
            .bind(&store.id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result)
    })
    .await
}

#[derive(sqlx::FromRow)]
pub(super) struct Event {
    #[sqlx(flatten)]
    pub(super) acceptance: Acceptance,
    pub(super) manifest_json: String,
    pub(super) accepted_at_ms: i64,
}

pub(super) async fn event(store: &Store, id: i64) -> Result<Event> {
    remote(async {
        let (mut tx, frontier) = permitted(store).await?;
        let event = sqlx::query_as(
            "SELECT a.event_id,a.run_id,a.generation,a.candidate_id,a.request_hash,a.manifest_hash,
                    c.manifest_json,a.accepted_at_ms
             FROM public.publication_acceptances a
             JOIN public.publication_candidates c USING(store_id,candidate_id,run_id,manifest_hash,request_hash)
             WHERE a.store_id=$1 AND a.event_id=$2 AND c.state='accepted'"
        ).bind(&store.id).bind(id).fetch_optional(&mut *tx).await?.ok_or(StorageError::Missing)?;
        let _admission = admit(store, frontier)?;
        tx.commit().await?;
        Ok(event)
    }).await
}

async fn committed(tx: &mut sqlx::PgConnection, store: &Store, id: i64) -> Result<Acceptance> {
    sqlx::query_as(
        "SELECT event_id,run_id,generation,candidate_id,request_hash,manifest_hash
         FROM public.publication_acceptances WHERE store_id=$1 AND event_id=$2 FOR SHARE",
    )
    .bind(&store.id)
    .bind(id)
    .fetch_optional(tx)
    .await?
    .ok_or_else(|| StorageError::Missing.into())
}

/// A failed attempt can never replace a verified receipt. On an ambiguous
/// commit a retry must match all immutable fields, including file identity.
async fn persist(
    store: &Store,
    id: i64,
    retry: i64,
    verified: Option<(&Acceptance, &str, &str)>,
) -> Result<()> {
    remote(async {
        let (mut tx, frontier) = permitted(store).await?;
        let (acceptance,path,hash,time) = match verified {
            Some((acceptance,path,hash)) => (Some(acceptance),Some(path),Some(hash),Some(now())),
            None => (None,None,None,None)
        };
        let current = committed(&mut tx, store, id).await?;
        ensure!(acceptance.is_none_or(|a| a == &current), StorageError::Integrity);
        let inserted = sqlx::query(
            "INSERT INTO public.review_storage_event_archives AS b
                (store_id,event_id,run_id,generation,candidate_id,acceptance_hash,request_hash,
                 next_attempt_ms,archive_path,manifest_hash,verified_at_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             ON CONFLICT (store_id,event_id) DO UPDATE SET
                next_attempt_ms=EXCLUDED.next_attempt_ms, archive_path=EXCLUDED.archive_path,
                manifest_hash=EXCLUDED.manifest_hash, verified_at_ms=EXCLUDED.verified_at_ms
             WHERE b.verified_at_ms IS NULL AND b.run_id=EXCLUDED.run_id
                AND b.generation=EXCLUDED.generation AND b.candidate_id=EXCLUDED.candidate_id
                AND b.acceptance_hash=EXCLUDED.acceptance_hash AND b.request_hash=EXCLUDED.request_hash"
        ).bind(&store.id).bind(id).bind(&current.run_id).bind(current.generation)
          .bind(&current.candidate_id).bind(&current.manifest_hash).bind(&current.request_hash)
          .bind(retry).bind(path).bind(hash).bind(time).execute(&mut *tx).await?;
        if inserted.rows_affected()==0 {
            let existing = pointer(&mut tx,store,&current).await?.ok_or(StorageError::Integrity)?;
            if let Some((_,path,hash)) = verified {
                ensure!(existing.0==path && existing.1==hash, StorageError::Integrity);
            }
        }
        let _admission = admit(store, frontier)?;
        tx.commit().await
            .context("archive_receipt_unconfirmed")
    }).await
}

pub(in crate::review_storage) async fn defer(store: &Store, id: i64, retry: i64) -> Result<()> {
    persist(store, id, retry, None).await
}

async fn pointer(
    tx: &mut sqlx::PgConnection,
    store: &Store,
    a: &Acceptance,
) -> Result<Option<(String, String)>> {
    let row = sqlx::query(
        "SELECT run_id,generation,candidate_id,acceptance_hash,request_hash,archive_path,manifest_hash
         FROM public.review_storage_event_archives WHERE store_id=$1 AND event_id=$2"
    ).bind(&store.id).bind(a.event_id).fetch_optional(tx).await?;
    let Some(row) = row else { return Ok(None) };
    ensure!(
        row.try_get::<String, _>(0)? == a.run_id
            && row.try_get::<i64, _>(1)? == a.generation
            && row.try_get::<String, _>(2)? == a.candidate_id
            && row.try_get::<String, _>(3)? == a.manifest_hash
            && row.try_get::<String, _>(4)? == a.request_hash,
        StorageError::Integrity
    );
    Ok(row.try_get::<Option<String>, _>(5)?.zip(row.try_get(6)?))
}

pub(in crate::review_storage) async fn pointers(
    store: &Store,
) -> Result<Vec<(i64, String, String)>> {
    remote(async {
        let mut tx = begin(store).await?;
        let rows = sqlx::query_as(
            "SELECT event_id,archive_path,manifest_hash FROM public.review_storage_event_archives
             WHERE store_id=$1 AND verified_at_ms IS NOT NULL",
        )
        .bind(&store.id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    })
    .await
}

// A deterministic, content-addressed seal beside the verified archive is
// independent of the database being restored. Only restore looks it up. It
// cannot confirm a live job, fabricate an acceptance, or advance the frontier.
fn seal_name(store_id: &str, a: &Acceptance) -> Result<String> {
    let identity = serde_json::to_vec(&(
        store_id,
        a.event_id,
        &a.run_id,
        a.generation,
        &a.candidate_id,
        &a.manifest_hash,
        &a.request_hash,
    ))?;
    Ok(format!(
        "verified-{}-{}.sha256",
        a.event_id,
        sha256_hex(&identity)
    ))
}

async fn sealed_hash(path: &Path) -> Result<Option<String>> {
    let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() == 64,
        StorageError::Integrity
    );
    let hash = tokio::fs::read_to_string(path).await?;
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        StorageError::Integrity
    );
    Ok(Some(hash))
}

pub(super) async fn record(store: &Store, a: &Acceptance, root: &Path, hash: &str) -> Result<()> {
    let name = seal_name(&store.id, a)?;
    let seal = root.join(&name);
    if sealed_hash(&seal).await?.is_none() {
        durable(root, &name, hash.as_bytes()).await?;
    }
    ensure!(
        sealed_hash(&seal).await?.as_deref() == Some(hash),
        StorageError::Integrity
    );
    let file = root.join(format!("accepted-{}-{hash}.json", a.event_id));
    let path = file.to_str().ok_or(StorageError::Integrity)?;
    persist(store, a.event_id, 0, Some((a, path, hash))).await
}

pub(super) async fn restore_pointer(
    pool: &PgPool,
    a: &Acceptance,
) -> Result<Option<(String, String)>> {
    let (id, registered) = if let Some(store) = session_store::get(pool) {
        let registered = remote(async {
            let mut tx = begin(&store).await?;
            ensure!(
                &committed(&mut tx, &store, a.event_id).await? == a,
                StorageError::Integrity
            );
            let result = pointer(&mut tx, &store, a).await?;
            tx.commit().await?;
            Ok(result)
        })
        .await?;
        (store.id.clone(), registered)
    } else {
        anyhow::bail!(StorageError::Unavailable);
    };
    let root = super::super::lifecycle::owned_root(pool, "archives").await?;
    let Some(hash) = sealed_hash(&root.join(seal_name(&id, a)?)).await? else {
        ensure!(registered.is_none(), StorageError::Missing);
        return Ok(None);
    };
    let path = root.join(format!("accepted-{}-{hash}.json", a.event_id));
    ensure!(
        tokio::fs::symlink_metadata(&path).await?.is_file(),
        StorageError::Integrity
    );
    let result = (
        path.to_str().ok_or(StorageError::Integrity)?.to_owned(),
        hash,
    );
    ensure!(
        registered.is_none_or(|pointer| pointer == result),
        StorageError::Integrity
    );
    Ok(Some(result))
}
