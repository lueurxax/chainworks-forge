//! Private PostgreSQL preparation. Only a confirmed synchronous COMMIT wakes
//! successful callers. Acceptance remains a separate guarded operation.
mod rows;
use super::{
    backend::candidate_publisher, bounded, decisions, PreparedCandidate, StorageError,
    REMOTE_DEADLINE,
};
use anyhow::Result;
use rows::write_candidate;
use sqlx::{Connection, PgPool, Postgres, Transaction};
use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{timeout_at, Instant},
};

const QUEUE_CAPACITY: usize = 16;
const MAX_GROUP_SIZE: usize = 8;
const MAX_GROUPS_IN_FLIGHT: usize = 2;
const MAX_COALESCE: Duration = Duration::from_millis(2);
// Bound the bytes retained by the queue and the work one caller can add to a
// neighbour's transaction. Large publications use the same durable writer alone.
const MAX_QUEUED_CANDIDATE_BYTES: usize = 512 * 1024;

pub(super) struct CandidatePublisher {
    pool: PgPool,
    queue: OnceLock<mpsc::Sender<Submission>>,
}

impl CandidatePublisher {
    pub(super) fn new(pool: PgPool) -> Self {
        Self {
            pool,
            queue: OnceLock::new(),
        }
    }

    fn queue(&self) -> &mpsc::Sender<Submission> {
        self.queue.get_or_init(|| {
            let (send, receive) = mpsc::channel(QUEUE_CAPACITY);
            tokio::spawn(dispatch(self.pool.clone(), receive));
            send
        })
    }
}

struct Publication<'a> {
    candidate: Cow<'a, PreparedCandidate>,
    manifest_json: String,
    outputs: BTreeMap<String, Cow<'a, [u8]>>,
    decision_bytes: BTreeMap<String, Vec<u8>>,
}

impl<'a> Publication<'a> {
    fn new(candidate: &'a PreparedCandidate, values: &'a BTreeMap<String, String>) -> Result<Self> {
        let extracted = decisions::extract(candidate.manifest.run_id.parse()?, values)?;
        anyhow::ensure!(
            extracted.fragments == candidate.manifest.decisions,
            StorageError::Integrity
        );
        let mut outputs = BTreeMap::new();
        for name in &candidate.manifest.remote_outputs {
            let value = values.get(name).ok_or(StorageError::Integrity)?;
            outputs.insert(name.clone(), Cow::Borrowed(value.as_bytes()));
        }
        Ok(Self {
            candidate: Cow::Borrowed(candidate),
            manifest_json: serde_json::to_string(&candidate.manifest)?,
            outputs,
            decision_bytes: extracted.bytes,
        })
    }

    fn bytes(&self) -> usize {
        self.manifest_json.len()
            + self
                .outputs
                .values()
                .map(|value| value.len())
                .sum::<usize>()
            + self.decision_bytes.values().map(Vec::len).sum::<usize>()
    }

    fn into_owned(self) -> Publication<'static> {
        Publication {
            candidate: Cow::Owned(self.candidate.into_owned()),
            manifest_json: self.manifest_json,
            outputs: self
                .outputs
                .into_iter()
                .map(|(name, body)| (name, Cow::Owned(body.into_owned())))
                .collect(),
            decision_bytes: self.decision_bytes,
        }
    }
}

struct Submission {
    repository: PgPool,
    publication: Publication<'static>,
    deadline: Instant,
    committed: oneshot::Sender<()>,
    admission: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

/// Persist and verify the immutable manifest, original bytes and decision
/// fragments before the caller may mark this private candidate prepared.
pub async fn publish_postgres(
    repository: &PgPool,
    candidate: &PreparedCandidate,
    values: &BTreeMap<String, String>,
) -> Result<()> {
    let publication = Publication::new(candidate, values)?;
    // Confirm before acquiring the physical connection, even on a pool of
    // one. The queued producer retains this admission if its caller leaves.
    let admission = crate::session_store::publication_read(repository).await;
    if admission.is_some() {
        crate::session_store::authority::confirm(repository).await?;
    } else {
        crate::session_store::authority::publication::candidate(repository, candidate).await?;
    }
    let publisher = candidate_publisher(repository).await?;
    if publication.bytes() > MAX_QUEUED_CANDIDATE_BYTES {
        return bounded(async {
            let (mut tx, start) = begin_durable(&publisher.pool).await?;
            write_candidate(&mut tx, repository, &publication).await?;
            commit(tx, start, 1, 1).await
        })
        .await;
    }
    let deadline = Instant::now() + REMOTE_DEADLINE;
    timeout_at(deadline, async {
        // Backpressure before copying remote bytes. The same deadline includes
        // queueing, pool/lock waits, verification and the durable commit.
        let slot = publisher
            .queue()
            .reserve()
            .await
            .map_err(|_| StorageError::Unavailable)?;
        let (committed, receipt) = oneshot::channel();
        slot.send(Submission {
            repository: repository.clone(),
            publication: publication.into_owned(),
            deadline,
            committed,
            admission,
        });
        receipt.await.map_err(|_| StorageError::Unavailable)
    })
    .await
    .map_err(|_| StorageError::Unavailable)??;
    Ok(())
}

/// A standalone namespace has one authenticated PostgreSQL pool. Use the
/// same single-candidate durable commit as the large-publication writer.
pub(crate) async fn publish_owned(
    store:&crate::session_store::Store,
    candidate:&PreparedCandidate,
    values:&BTreeMap<String,String>,
)-> Result<()> {
    let publication=Publication::new(candidate,values)?;
    let _admission=store.publication_read().await;
    crate::session_store::authority::native::require_confirmed(store)?;
    bounded(async {
        let (mut tx,start)=begin_durable(&store.pg).await?;
        rows::write_owned(&mut tx,store,&publication).await?;
        commit(tx,start,1,1).await
    }).await
}

/// Server ownership spans COMMIT even if the native caller or connection
/// disappears before observing the outcome. Both physical writers use it.
pub(super) async fn lock_candidate(
    conn: &mut sqlx::PgConnection,
    id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 115008))")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

async fn begin_durable(
    pool: &PgPool,
) -> Result<(Transaction<'static, Postgres>, Instant), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let start = Instant::now();
    let (fsync, synchronous_commit): (String, String) = sqlx::query_as(
        "SELECT current_setting('fsync'), set_config('synchronous_commit', 'on', true)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if fsync != "on" || synchronous_commit != "on" {
        return Err(sqlx::Error::Protocol("durability unavailable".into()));
    }
    Ok((tx, start))
}

async fn dispatch(pool: PgPool, mut queue: mpsc::Receiver<Submission>) {
    let mut groups = JoinSet::new();
    loop {
        let first = tokio::select! {
            _ = pool.close_event() => break,
            first = queue.recv() => match first { Some(first) => first, None => break },
        };
        let mut group = vec![first];
        while groups.try_join_next().is_some() {}
        if groups.len() == MAX_GROUPS_IN_FLIGHT {
            groups.join_next().await;
        }
        // A lone caller goes straight to PostgreSQL. Only an overlapping
        // transaction or a ready backlog opens a short collection window.
        if !groups.is_empty() || !queue.is_empty() {
            let until = Instant::now() + MAX_COALESCE;
            while group.len() < MAX_GROUP_SIZE {
                match timeout_at(until, queue.recv()).await {
                    Ok(Some(request)) => group.push(request),
                    _ => break,
                }
            }
        }
        group.retain(|request| !request.committed.is_closed() && request.deadline > Instant::now());
        if let Some(deadline) = group.iter().map(|request| request.deadline).max() {
            let pool = pool.clone();
            groups.spawn(async move {
                // Losing the connection or the commit reply drops every remaining
                // sender. The original candidate identity supports safe recovery.
                let _ = timeout_at(deadline, write_group(&pool, group)).await;
            });
        }
    }
    while groups.join_next().await.is_some() {}
}

async fn write_group(pool: &PgPool, mut group: Vec<Submission>) -> Result<(), sqlx::Error> {
    let (mut tx, start) = begin_durable(pool).await?;
    // Two batches can overlap. Acquire candidate row locks in a stable order
    // if concurrent redeliveries put the same candidates into both batches.
    group.sort_by(|a, b| {
        a.publication
            .candidate
            .candidate_id
            .cmp(&b.publication.candidate.candidate_id)
    });
    let count = group.len();
    let mut successful = Vec::with_capacity(count);
    for submission in group {
        if submission.committed.is_closed() || Instant::now() >= submission.deadline {
            continue;
        }
        if count == 1 {
            write_candidate(&mut tx, &submission.repository, &submission.publication).await?;
        } else {
            let mut candidate = tx.begin().await?;
            if write_candidate(&mut candidate, &submission.repository, &submission.publication)
                .await
                .is_err()
            {
                candidate.rollback().await?;
                continue;
            }
            candidate.commit().await?;
        }
        successful.push((submission.committed, submission.admission));
    }
    if successful.is_empty() {
        return tx.rollback().await;
    }
    commit(tx, start, count, successful.len()).await?;
    for (subscriber, _admission) in successful {
        let _ = subscriber.send(());
    }
    Ok(())
}

async fn commit(
    tx: Transaction<'_, Postgres>,
    start: Instant,
    candidates: usize,
    prepared: usize,
) -> Result<(), sqlx::Error> {
    let committing = Instant::now();
    tx.commit().await?;
    tracing::info!(
        candidates,
        prepared,
        commit_roundtrip_us = committing.elapsed().as_micros() as u64,
        after_begin_through_commit_us = start.elapsed().as_micros() as u64,
        "review storage PostgreSQL publication committed"
    );
    Ok(())
}

#[cfg(test)]
#[path = "publication/physical_pause.rs"]
pub(crate) mod physical_pause;
