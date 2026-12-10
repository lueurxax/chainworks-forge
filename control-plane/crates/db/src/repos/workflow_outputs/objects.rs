use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::{Row, SqliteConnection};
use tokio::io::AsyncReadExt;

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
}

pub(super) async fn object_root(conn: &mut SqliteConnection) -> Result<Option<PathBuf>> {
    let db: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
            .fetch_one(conn)
            .await?;
    // In-memory SQLite instances keep their immutable objects in memory as well.
    Ok((!db.is_empty()).then(|| PathBuf::from(format!("{db}.workflow-objects"))))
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
            let path = root.join(hash);
            match tokio::fs::symlink_metadata(&path).await {
                Ok(_) => {
                    // This also verifies ownership of the bytes behind an existing digest.
                    read_external(root, hash, value.len() as i64).await?;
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
        }
        Ok(())
    }

    pub async fn register(&self, conn: &mut SqliteConnection) -> Result<()> {
        self.register_partitioned(conn, &BTreeSet::new()).await
    }

    pub async fn register_partitioned(
        &self,
        conn: &mut SqliteConnection,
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
                "INSERT INTO workflow_output_objects (sha256, size_bytes, inline_body)
                 VALUES (?, ?, ?) ON CONFLICT(sha256) DO NOTHING",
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

async fn read_external(root: &Path, hash: &str, size: i64) -> Result<Vec<u8>> {
    #[cfg(test)]
    if let Ok(pause) = PAUSE_EXTERNAL_READ.try_with(std::sync::Arc::clone) {
        pause.0.notify_one();
        pause.1.notified().await;
    }
    let dir = tokio::fs::symlink_metadata(root).await?;
    if !dir.is_dir() || hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(OutputError::Corrupt.into());
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(root.join(hash)).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file()
        || metadata.len() != size as u64
        || metadata.len() > MAX_BUNDLE_BYTES as u64
    {
        return Err(OutputError::Corrupt.into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(metadata.len() + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as i64 != size || sha256_hex(&bytes) != hash {
        return Err(OutputError::Corrupt.into());
    }
    Ok(bytes)
}

pub(super) async fn content(conn: &mut SqliteConnection, hash: &str) -> Result<String> {
    let row =
        sqlx::query("SELECT size_bytes, inline_body FROM workflow_output_objects WHERE sha256 = ?")
            .bind(hash)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(OutputError::Corrupt)?;
    let size: i64 = row.try_get("size_bytes")?;
    let bytes = if let Some(inline) = row.try_get::<Option<Vec<u8>>, _>("inline_body")? {
        if inline.len() as i64 != size || sha256_hex(&inline) != hash {
            return Err(OutputError::Corrupt.into());
        }
        inline
    } else {
        let root = object_root(conn).await?.ok_or(OutputError::Corrupt)?;
        read_external(&root, hash, size)
            .await
            .map_err(|e| e.context(OutputError::Corrupt))?
    };
    String::from_utf8(bytes).map_err(|_| OutputError::Corrupt.into())
}

/// Internal transaction validation reads only the verified scoped local
/// memory cache. It never reads the filesystem or PostgreSQL. Cache misses
/// queue bounded outside-writer prefetch. Normal public reads verify PostgreSQL.
pub(super) async fn content_for_output(
    conn: &mut SqliteConnection,
    run: domain::ids::RunId,
    name: &str,
    generation: i64,
    hash: &str,
) -> Result<String> {
    if crate::review_storage::routes::route_conn(conn, run)
        .await?
        .backend
        == crate::review_storage::POSTGRES_BACKEND
        && crate::review_storage::is_review_output(name)
    {
        let location = crate::review_storage::candidates::location_tx(conn, run, name, generation)
            .await?
            .ok_or(crate::review_storage::StorageError::Missing)?;
        anyhow::ensure!(
            location.reference.sha256 == hash,
            crate::review_storage::StorageError::Integrity
        );
        let root = crate::review_storage::bodies::root_for_conn(conn).await?;
        let bytes = match crate::review_storage::body_cache::read(&root, &location.reference) {
            Ok(bytes) => bytes,
            Err(error) => {
                crate::review_storage::validation_prefetch::request(&root, run, name, generation);
                return Err(error);
            }
        };
        return String::from_utf8(bytes.to_vec())
            .map_err(|_| crate::review_storage::StorageError::Integrity.into());
    }
    content(conn, hash).await
}
