use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::review_storage::{body_cache, StorageError};
use anyhow::{Context, Result};
use sqlx::{Connection, Row, PgConnection};

use crate::evidence_spool::{create_spool_parent_safe, sha256_hex, write_and_commit};

use super::OutputError;

const INLINE_BYTES: usize = 2048;
const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

#[cfg(test)]
tokio::task_local! {
    pub(super) static PAUSE_EXTERNAL_READ: std::sync::Arc<(tokio::sync::Notify, tokio::sync::Notify)>;
}

pub(super) struct Objects<'a> {
    pub hashes: BTreeMap<&'a str, String>,
    values: &'a BTreeMap<String, String>,
    root: Option<PathBuf>,
    force_external: BTreeSet<String>,
    validation_pins: std::sync::Mutex<BTreeMap<String, body_cache::Pin>>,
}

pub(in crate::repos) async fn object_root(conn: &mut PgConnection) -> Result<Option<PathBuf>> {
    Ok(Some(crate::session_store::connection::connection_objects(conn).await?))
}

impl<'a> Objects<'a> {
    pub fn new(root: Option<PathBuf>, values: &'a BTreeMap<String, String>) -> Result<Self> {
        let mut size = 0usize;
        let mut hashes = BTreeMap::new();
        for (name, value) in values {
            size = size.saturating_add(value.len());
            if size > MAX_BUNDLE_BYTES || name.is_empty() || name.len() > 1024 {
                return Err(OutputError::InvalidRequest.into());
            }
            hashes.insert(name.as_str(), sha256_hex(value.as_bytes()));
        }
        Ok(Self {
            hashes,
            values,
            root,
            force_external: BTreeSet::new(),
            validation_pins: std::sync::Mutex::new(BTreeMap::new()),
        })
    }

    pub fn new_external(
        root: Option<PathBuf>,
        values: &'a BTreeMap<String, String>,
        names: BTreeSet<String>,
    ) -> Result<Self> {
        let mut objects = Self::new(root, values)?;
        objects.force_external = names;
        Ok(objects)
    }

    pub async fn make_durable(&self) -> Result<()> {
        self.make_durable_except(&BTreeSet::new()).await
    }

    /// A small private body may already be registered without inline bytes
    /// by an earlier remote publication. The private reader needs its own
    /// durable spool copy in that case, even if its output name differs.
    pub(super) fn require_private_spool(&mut self, external: &BTreeSet<String>) {
        for (name, hash) in &self.hashes {
            if external.contains(hash) {
                self.force_external.insert((*name).to_owned());
            }
        }
    }

    pub(super) fn needs_private_spool(&self, remote: &BTreeSet<String>) -> bool {
        self.root.is_some()
            && self.values.iter().any(|(name, body)| {
                !remote.contains(name)
                    && (self.force_external.contains(name) || body.len() > INLINE_BYTES)
            })
    }

    /// PostgreSQL stores the same uppercase hex as the snapshot catalogue.
    /// A digest reused under multiple names has just one immutable row.
    pub(super) fn private_rows(&self) -> Result<String> {
        use std::fmt::Write;
        let mut rows: BTreeMap<&str, (usize, Option<String>)> = BTreeMap::new();
        for (name, hash) in &self.hashes {
            let bytes = self.values[*name].as_bytes();
            if self.force_external.contains(*name)
                || (self.root.is_some() && bytes.len() > INLINE_BYTES)
            {
                rows.insert(hash, (bytes.len(), None));
            } else if !rows.contains_key(hash.as_str()) {
                let mut encoded = String::with_capacity(bytes.len() * 2);
                for byte in bytes {
                    write!(&mut encoded, "{byte:02X}")?;
                }
                rows.insert(hash, (bytes.len(), Some(encoded)));
            }
        }
        let rows: Vec<_> = rows
            .into_iter()
            .map(|(hash, (size, inline))| {
                serde_json::json!({
                    "sha256": hash, "size_bytes": size, "inline_body": inline,
                })
            })
            .collect();
        Ok(serde_json::to_string(&rows)?)
    }

    pub async fn make_durable_except(&self, remote: &BTreeSet<String>) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let mut initialized = false;
        for (name, hash) in &self.hashes {
            if remote.contains(*name) {
                continue;
            }
            let value = &self.values[*name];
            if value.len() <= INLINE_BYTES && !self.force_external.contains(*name) {
                continue;
            }
            if !initialized {
                let parent = root
                    .parent()
                    .context("missing workflow object store parent")?;
                create_spool_parent_safe(parent, root).await?;
                // Persist the store directory entry itself as well as object entries.
                tokio::fs::File::open(parent).await?.sync_all().await?;
                initialized = true;
            }
            // Order installations before inspecting the destination. Equal
            // digests use the same lane. Producers never hold a SQL lease or
            // an open file while queued, and each owns only one lane at once.
            let lane = hash.get(..2).and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or(OutputError::Corrupt)? as usize % INSTALLS.len();
            let deadline = tokio::time::Instant::now() + crate::review_storage::REMOTE_DEADLINE;
            let install = tokio::time::timeout_at(deadline, INSTALLS[lane].lock())
                .await.map_err(|_| StorageError::Unavailable)?;
            let path = root.join(hash);
            match tokio::fs::symlink_metadata(&path).await {
                Ok(_) => {
                    // An earlier installation cannot vouch for the current
                    // file. Verify it in the remaining budget of this attempt.
                    let access = FileAccess::Install { deadline, _owner: install };
                    read_external(root, hash, value.len() as i64, access).await?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let temp = root.join(format!(".incoming-{}", uuid::Uuid::new_v4()));
                    if let Err(e) = write_and_commit(value.as_bytes(), &temp, &path, root).await {
                        let _ = tokio::fs::remove_file(temp).await;
                        return Err(e);
                    }
                }
                Err(e) => return Err(e.into()),
            }
            let reference = body_cache::local_reference(hash, value.len() as i64);
            body_cache::remember(root, &reference, value.as_bytes())?;
            let pin = body_cache::pin(root, &reference)?;
            self.validation_pins
                .lock()
                .map_err(|_| StorageError::Unavailable)?
                .entry(hash.clone())
                .or_insert(pin);
        }
        Ok(())
    }

    pub async fn register(&self, conn: &mut PgConnection) -> Result<()> {
        self.register_partitioned(conn, &BTreeSet::new()).await
    }

    pub async fn register_partitioned(
        &self,
        conn: &mut PgConnection,
        remote: &BTreeSet<String>,
    ) -> Result<()> {
        anyhow::ensure!(
            object_root(conn).await? == self.root,
            "workflow object store changed"
        );
        for (name, hash) in &self.hashes {
            let bytes = self.values[*name].as_bytes();
            let inline = (!remote.contains(*name)
                && (self.root.is_none()
                    || (bytes.len() <= INLINE_BYTES && !self.force_external.contains(*name))))
            .then_some(bytes);
            sqlx::query(
                "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS sha256, ($2)::bigint AS size_bytes, ($3)::bytea AS inline_body
)
INSERT INTO workflow_output_objects (sha256,size_bytes,inline_body)
    SELECT excluded.sha256,excluded.size_bytes,excluded.inline_body FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_output_objects WHERE (workflow_output_objects.sha256=excluded.sha256))",
            )
            .bind(hash)
            .bind(bytes.len() as i64)
            .bind(inline)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }
}

use tokio::sync::{Semaphore, SemaphorePermit};

struct FileReadBudget {
    readers: Semaphore,
    waiting: Semaphore,
}

impl FileReadBudget {
    const fn new() -> Self {
        Self {
            readers: Semaphore::const_new(4),
            waiting: Semaphore::const_new(1),
        }
    }

    fn immediate(&self) -> Result<SemaphorePermit<'_>> {
        Ok(self
            .readers
            .try_acquire()
            .map_err(|_| StorageError::Unavailable)?)
    }

    async fn detached(&self) -> Result<SemaphorePermit<'_>> {
        if let Ok(permit) = self.readers.try_acquire() {
            return Ok(permit);
        }
        // Only one reader without a database lease may wait for a busy slot.
        // Cancellation drops its place without starting any physical I/O.
        let _waiting = self
            .waiting
            .try_acquire()
            .map_err(|_| StorageError::Unavailable)?;
        Ok(self
            .readers
            .acquire()
            .await
            .map_err(|_| StorageError::Unavailable)?)
    }
}

// Even simultaneous private submissions can occupy at most half the
// physical readers. Public exact reads still share the full file budget.
static INSTALLS: [tokio::sync::Mutex<()>; 2] =
    [const { tokio::sync::Mutex::const_new(()) }; 2];

enum FileAccess {
    Immediate,
    Detached,
    Install {
        deadline: tokio::time::Instant,
        _owner: tokio::sync::MutexGuard<'static, ()>,
    },
}

static FILE_READS: FileReadBudget = FileReadBudget::new();
// Borrowed preflights share one external-I/O budget across local files and PG.
// Never wait for this permit while retaining SQLite: its five-connection pool
// must keep a slot available for independent operator work. The separate file
// permit still follows the physical blocking job, including after cancellation.
static BORROWED_EXTERNAL_PREFLIGHT_PERMITS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(4);
async fn read_external(root: &Path, hash: &str, size: i64, access: FileAccess) -> Result<Vec<u8>> {
    #[cfg(test)]
    if let Ok(pause) = PAUSE_EXTERNAL_READ.try_with(std::sync::Arc::clone) {
        pause.0.notify_one();
        pause.1.notified().await;
    }
    let now = tokio::time::Instant::now();
    let deadline = match &access {
        FileAccess::Install { deadline, .. } => *deadline,
        _ => now + crate::review_storage::REMOTE_DEADLINE,
    };
    anyhow::ensure!(now < deadline, StorageError::Unavailable);
    let permit = match &access {
        FileAccess::Immediate => FILE_READS.immediate().inspect_err(|_| {
            tracing::warn!(target: "db::pool", "File verification refused while holding a connection");
        })?,
        FileAccess::Detached | FileAccess::Install { .. } => tokio::time::timeout_at(deadline, FILE_READS.detached())
            .await
            .map_err(|_| StorageError::Unavailable)?
            .inspect_err(|_| {
                tracing::warn!(target: "db::pool", "File verification wait slot occupied");
            })?,
    };
    let root = root.to_owned();
    let hash = hash.to_owned();
    let scope_owner = super::scoped_body_read::owner();
    // Cancellation does not release the permit ahead of the actual filesystem
    // operation. A broken mount cannot accumulate unbounded blocking jobs.
    tokio::time::timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let _permits = (permit, scope_owner, access);
            let dir = std::fs::symlink_metadata(&root)?;
            anyhow::ensure!(
                dir.is_dir() && hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
                OutputError::Corrupt
            );
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(root.join(&hash))?;
            let metadata = file.metadata()?;
            anyhow::ensure!(
                metadata.is_file()
                    && size >= 0
                    && metadata.len() == size as u64
                    && metadata.len() <= MAX_BUNDLE_BYTES as u64,
                OutputError::Corrupt
            );
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            file.take(metadata.len() + 1).read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() as i64 == size && sha256_hex(&bytes) == hash,
                OutputError::Corrupt
            );
            Ok::<_, anyhow::Error>(bytes)
        }),
    )
    .await
    .map_err(|_| StorageError::Unavailable)??
}

/// Owned read metadata allows public exact readers to release SQLite before
/// touching disk. Public reads always verify actual bytes, even with warm cache.
pub(super) struct OwnedRead {
    hash: String,
    size: i64,
    inline: Option<Vec<u8>>,
    root: Option<PathBuf>,
}
pub(super) async fn prepare_read(conn: &mut PgConnection, hash: &str) -> Result<OwnedRead> {
    let row =
        sqlx::query("SELECT size_bytes,inline_body FROM workflow_output_objects WHERE sha256=$1")
            .bind(hash)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(OutputError::Corrupt)?;
    let inline: Option<Vec<u8>> = row.try_get("inline_body")?;
    let root = if inline.is_none() {
        object_root(conn).await?
    } else {
        None
    };
    Ok(OwnedRead {
        hash: hash.to_owned(),
        size: row.try_get("size_bytes")?,
        inline,
        root,
    })
}
impl OwnedRead {
    pub(super) fn from_postgres(
        hash: String,
        size: i64,
        encoded: Option<&str>,
        root: Option<PathBuf>,
    ) -> Result<Self> {
        anyhow::ensure!(
            (0..=MAX_BUNDLE_BYTES as i64).contains(&size),
            OutputError::Corrupt
        );
        let inline = if let Some(hex) = encoded {
            anyhow::ensure!(
                hex.len() == size as usize * 2 && hex.is_ascii(),
                OutputError::Corrupt
            );
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| OutputError::Corrupt))
                .collect::<Result<Vec<_>, _>>()?;
            Some(bytes)
        } else {
            None
        };
        Ok(Self {
            hash,
            size,
            inline,
            root,
        })
    }

    pub(super) async fn read(self) -> Result<String> {
        self.read_with(FileAccess::Immediate).await
    }

    /// Only call after dropping the metadata connection. The permit wait
    /// and file verification consume the same overall read deadline.
    pub(super) async fn read_detached(self) -> Result<String> {
        self.read_with(FileAccess::Detached).await
    }

    async fn read_with(self, access: FileAccess) -> Result<String> {
        let bytes = if let Some(inline) = self.inline {
            anyhow::ensure!(
                inline.len() as i64 == self.size && sha256_hex(&inline) == self.hash,
                OutputError::Corrupt
            );
            inline
        } else {
            let root = self.root.ok_or(OutputError::Corrupt)?;
            let bytes = read_external(&root, &self.hash, self.size, access)
                .await
                .map_err(|error| {
                    if error.is::<StorageError>() {
                        error
                    } else {
                        error.context(OutputError::Corrupt)
                    }
                })?;
            let cached = body_cache::remember(
                &root,
                &body_cache::local_reference(&self.hash, self.size),
                &bytes,
            );
            if body_cache::capturing() {
                cached?;
            }
            bytes
        };
        String::from_utf8(bytes).map_err(|_| OutputError::Corrupt.into())
    }
}
pub(super) async fn content(conn: &mut PgConnection, hash: &str) -> Result<String> {
    prepare_read(conn, hash).await?.read().await
}

/// Internal transaction validation reads only the verified scoped local
/// memory cache. It never reads the filesystem or PostgreSQL. Cache misses
/// queue bounded outside-writer prefetch. Normal public reads verify PostgreSQL.
pub(super) async fn content_for_output(
    conn: &mut PgConnection,
    run: domain::ids::RunId,
    name: &str,
    generation: i64,
    hash: &str,
) -> Result<String> {
    let external_allowed = body_cache::in_preflight() && !conn.is_in_transaction();
    if crate::review_storage::routes::route_conn(conn, run)
        .await?
        .backend
        == crate::review_storage::POSTGRES_BACKEND
        && crate::review_storage::is_review_output(name)
    {
        let location = crate::review_storage::candidates::location_tx(conn, run, name, generation)
            .await?
            .ok_or(StorageError::Missing)?;
        anyhow::ensure!(location.reference.sha256 == hash, StorageError::Integrity);
        let root = crate::review_storage::bodies::root_for_conn(conn).await?;
        if !body_cache::contains(&root, &location.reference) && external_allowed {
            let _borrowed_external = BORROWED_EXTERNAL_PREFLIGHT_PERMITS
                .try_acquire()
                .map_err(|_| StorageError::Unavailable)?;
            let backend = crate::review_storage::backend_for_conn(conn)
                .await?
                .ok_or(StorageError::Unavailable)?;
            let bytes =
                crate::review_storage::candidates::read_postgres(&backend, run, name, &location)
                    .await?;
            body_cache::remember(&root, &location.reference, &bytes)?;
        }
        let bytes = match body_cache::read_for_validation(&root, &location.reference) {
            Ok(bytes) => bytes,
            Err(error) => {
                crate::review_storage::validation_prefetch::request(&root, run, name, generation);
                return Err(error);
            }
        };
        return String::from_utf8(bytes.to_vec()).map_err(|_| StorageError::Integrity.into());
    }
    let read = prepare_read(conn, hash).await?;
    if read.inline.is_some() {
        return read.read().await;
    }
    let root = read.root.clone().ok_or(OutputError::Corrupt)?;
    let reference = body_cache::local_reference(hash, read.size);
    if !body_cache::contains(&root, &reference) && external_allowed {
        let _borrowed_external = BORROWED_EXTERNAL_PREFLIGHT_PERMITS
            .try_acquire()
            .map_err(|_| StorageError::Unavailable)?;
        read.read().await?;
    }
    let bytes = match body_cache::read_for_validation(&root, &reference) {
        Ok(bytes) => bytes,
        Err(error) => {
            let key = crate::review_storage::bodies::root_for_conn(conn).await?;
            crate::review_storage::validation_prefetch::request(&key, run, name, generation);
            return Err(error);
        }
    };
    String::from_utf8(bytes.to_vec()).map_err(|_| OutputError::Corrupt.into())
}

#[cfg(test)]
mod validation_tests {
    use super::*;
    use crate::{
        repos::workflow_outputs,
        write_class::WriteLane,
        writer::{
            begin_registered_immediate_transaction, class_a_operation, register_shared_writer,
            DbWriter,
        },
    };
    use domain::ids::{IdeaId, RunId, StageExecutionId};
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    #[ignore = "owns the process-wide file budget, run with --test-threads=1"]
    async fn durable_submission_recheck_waits_for_a_physical_reader() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("objects");
        let body = "private evidence".repeat(4096);
        let values = BTreeMap::from([("evidence".to_owned(), body.clone())]);
        let remote = BTreeSet::new();
        Objects::new(Some(root.clone()), &values)?.make_durable_except(&remote).await?;
        let acceptance = Objects::new(Some(root.clone()), &values)?;
        let active = FILE_READS.readers.try_acquire_many(4)?;
        let waiting = acceptance.make_durable_except(&remote);
        tokio::pin!(waiting);
        tokio::select! {
            result = &mut waiting => panic!("recheck failed instead of waiting for a reader: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        assert_eq!(FILE_READS.readers.available_permits(), 0);
        assert_eq!(FILE_READS.waiting.available_permits(), 0);
        assert!(FILE_READS.detached().await.is_err());
        assert!(FILE_READS.immediate().is_err());
        drop(active);
        tokio::time::timeout(Duration::from_secs(2), &mut waiting).await??;
        assert_eq!(FILE_READS.readers.available_permits(), 4);
        assert_eq!(FILE_READS.waiting.available_permits(), 1);
        // Each private proposal must verify the installed bytes, even if a
        // concurrent proposal is already checking the same digest. Keep the
        // sole detached reader waiting and exercise admission above that limit.
        let active = FILE_READS.readers.try_acquire_many(4)?;
        let second = Objects::new(Some(root.clone()), &values)?;
        let both = async {
            tokio::try_join!(
                acceptance.make_durable_except(&remote),
                second.make_durable_except(&remote),
            )
        };
        tokio::pin!(both);
        tokio::select! {
            result = &mut both => panic!("concurrent installs overloaded detached verification: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        assert_eq!(FILE_READS.waiting.available_permits(), 0);
        assert!(FILE_READS.immediate().is_err());
        assert!(FILE_READS.detached().await.is_err());
        drop(active);
        tokio::time::timeout(Duration::from_secs(2), &mut both).await??;
        assert_eq!(FILE_READS.readers.available_permits(), 4);
        assert_eq!(FILE_READS.waiting.available_permits(), 1);
        // A warm pin cannot substitute for re-reading the durable object.
        std::fs::write(root.join(sha256_hex(body.as_bytes())), "x".repeat(body.len()))?;
        assert!(acceptance.make_durable_except(&remote).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_waiter_keeps_all_active_readers_and_releases_the_wait_slot() -> Result<()>
    {
        let budget = FileReadBudget::new();
        let active = budget.readers.try_acquire_many(4)?;
        let waited = tokio::time::timeout(Duration::from_millis(5), budget.detached()).await;
        assert!(waited.is_err());
        assert_eq!(budget.waiting.available_permits(), 1);
        assert_eq!(budget.readers.available_permits(), 0);
        drop(active);
        assert_eq!(budget.readers.available_permits(), 4);
        Ok(())
    }

    #[tokio::test]
    async fn detached_exact_read_survives_a_busy_file_pool_with_no_extra_reader() -> Result<()> {
        let budget = FileReadBudget::new();
        let active = budget.readers.try_acquire_many(4)?;
        let next = budget.detached();
        tokio::pin!(next);
        tokio::select! {
            biased;
            result = &mut next => panic!("read did not wait for a physical slot: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        assert!(budget.immediate().is_err());
        assert!(budget.detached().await.is_err());
        assert_eq!(budget.readers.available_permits(), 0);
        drop(active);
        let lease = next.await?;
        assert_eq!(budget.readers.available_permits(), 3);
        assert_eq!(budget.waiting.available_permits(), 1);
        drop(lease);
        assert_eq!(budget.readers.available_permits(), 4);
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_sqlite_cold_restart_prefetch_makes_bounded_fair_progress() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("original.db");
        let cold_path = dir.path().join("cold.db");
        let pool =
            crate::pg_fixture::open(&format!("{}", original.display())).await?;
        register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
        let (run, idea, stage) = (
            RunId::new(),
            IdeaId::new().to_string(),
            StageExecutionId::new().to_string(),
        );
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let good = "healthy non-review evidence ".repeat(4096);
        let mut values = BTreeMap::new();
        for i in 0..32 {
            values.insert(
                format!("bad_{i:02}"),
                format!("bad-{i}:{}", "x".repeat(4096)),
            );
        }
        values.insert("zz_healthy".into(), good.clone());
        workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "seed",
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
        let (cold, cleanup) = crate::pg_fixture::cold_unprimed(&pool, cold_path).await?;
        let cold_root = object_root(&mut *cold.acquire().await?).await?.unwrap();
        // Inject loss only into the verified, isolated restore. The healthy
        // file survives but must compete with all earlier prefetch misses.
        for (name, body) in &values {
            if name.starts_with("bad_") {
                std::fs::remove_file(cold_root.join(sha256_hex(body.as_bytes())))?;
            }
        }
        let op = class_a_operation(
            "workflow_outputs.commit",
            WriteLane::CriticalBarrier,
            "cold",
        );
        let mut tx = begin_registered_immediate_transaction(&cold, op, "test").await?;
        for name in values.keys() {
            let error = workflow_outputs::read_at_conn(&mut tx, run, name, 1)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error.downcast_ref::<StorageError>(),
                    Some(StorageError::Unavailable)
                ),
                "{error:#}"
            );
        }
        tx.rollback().await?;
        crate::review_storage::validation_prefetch::start(cold.clone()).await?;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut conn = cold.acquire().await?;
                if let Ok(Some(record)) =
                    workflow_outputs::read_at_conn(&mut conn, run, "zz_healthy", 1).await
                {
                    assert_eq!(record.content, good);
                    break Ok::<_, anyhow::Error>(());
                }
                drop(conn);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await??;
        crate::review_storage::validation_prefetch::shutdown(&cold).await?;
        cold.close().await;
        cleanup.await??;
        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_local_validation_never_waits_for_paused_filesystem_under_writer(
    ) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open(&format!(
            "{}",
            dir.path().join("local.db").display()
        ))
        .await?;
        register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
        let (run, idea, stage) = (
            RunId::new(),
            IdeaId::new().to_string(),
            StageExecutionId::new().to_string(),
        );
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let value = "large non-review P117 source ".repeat(4096);
        let values = BTreeMap::from([("native_source".into(), value.clone())]);
        workflow_outputs::commit(
            &pool,
            &workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "large",
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
        // A fresh exact read verifies the real file before validation starts.
        assert_eq!(
            workflow_outputs::read_at(&pool, run, "native_source", 1)
                .await?
                .unwrap()
                .content,
            value
        );
        let pause = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
        let reader_pool = pool.clone();
        let reader = tokio::spawn(PAUSE_EXTERNAL_READ.scope(pause.clone(), async move {
            workflow_outputs::read_at(&reader_pool, run, "native_source", 1).await
        }));
        pause.0.notified().await;
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        let validation_pool = pool.clone();
        let writer = tokio::spawn(PAUSE_EXTERNAL_READ.scope(pause.clone(), async move {
            let op = class_a_operation(
                "workflow_outputs.commit",
                WriteLane::CriticalBarrier,
                "validate",
            );
            let mut tx =
                begin_registered_immediate_transaction(&validation_pool, op, "test").await?;
            let _ = ready.send(());
            let record = workflow_outputs::read_at_conn(&mut tx, run, "native_source", 1)
                .await?
                .unwrap();
            tx.commit().await?;
            Ok::<_, anyhow::Error>(record.content)
        }));
        ready_rx.await?;
        let independent = tokio::time::timeout(Duration::from_millis(500), async {
            let op = class_a_operation(
                "workflow_outputs.commit",
                WriteLane::CriticalBarrier,
                "independent",
            );
            let mut tx = begin_registered_immediate_transaction(&pool, op, "test").await?;
            sqlx::query("UPDATE ideas SET title='responsive' WHERE id=$1")
                .bind(&idea)
                .execute(&mut **tx)
                .await?;
            tx.commit().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await;
        let reader_still_paused = !reader.is_finished();
        pause.1.notify_waiters();
        assert_eq!(writer.await??, value);
        assert_eq!(reader.await??.unwrap().content, value);
        assert!(
            reader_still_paused,
            "proof must keep real filesystem reader paused"
        );
        assert!(
            independent.is_ok(),
            "shared writer waited for filesystem validation: {independent:?}"
        );
        independent??;
        // Fresh public reads must continue checking real bytes despite a warm cache.
        let root = object_root(&mut *pool.acquire().await?).await?.unwrap();
        tokio::fs::write(root.join(sha256_hex(value.as_bytes())), b"corrupted").await?;
        assert!(workflow_outputs::read_at(&pool, run, "native_source", 1)
            .await
            .is_err());
        Ok(())
    }
}

#[cfg(test)]
mod pool_isolation_tests;
