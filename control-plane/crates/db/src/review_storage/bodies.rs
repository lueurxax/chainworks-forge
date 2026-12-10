//! Scope-qualified raw bytes, using the evidence spool's fsync/no-clobber
//! mechanism. The same bytes in different scopes have independent lifetimes.
use super::StorageError;
use crate::evidence_spool::{create_spool_parent_safe, sha256_hex, write_and_commit};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BodyRef {
    pub access_scope_id: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime_type: String,
}

pub async fn root_for_conn(conn: &mut SqliteConnection) -> Result<PathBuf> {
    let file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(&mut *conn)
            .await?;
    if !file.is_empty() {
        return Ok(PathBuf::from(format!("{file}.review-bodies")));
    }
    let id: String =
        sqlx::query_scalar("SELECT database_id FROM review_storage_identity WHERE singleton=1")
            .fetch_one(conn)
            .await?;
    Ok(std::env::temp_dir().join(format!("chainworks-review-bodies-{id}")))
}
pub fn path(root: &Path, reference: &BodyRef) -> Result<PathBuf> {
    anyhow::ensure!(
        !reference.access_scope_id.is_empty()
            && reference.sha256.len() == 64
            && reference.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && reference.size_bytes >= 0
            && reference.size_bytes <= MAX_BODY_BYTES as i64,
        StorageError::Integrity
    );
    Ok(root
        .join(sha256_hex(reference.access_scope_id.as_bytes()))
        .join(&reference.sha256))
}
pub async fn put(root: &Path, scope: &str, bytes: &[u8], mime: &str) -> Result<BodyRef> {
    anyhow::ensure!(
        !scope.is_empty()
            && scope.len() <= 4096
            && bytes.len() <= MAX_BODY_BYTES
            && mime.len() <= 256,
        StorageError::Integrity
    );
    let reference = BodyRef {
        access_scope_id: scope.to_owned(),
        sha256: sha256_hex(bytes),
        size_bytes: bytes.len() as i64,
        mime_type: mime.to_owned(),
    };
    let final_path = path(root, &reference)?;
    let parent = final_path.parent().ok_or(StorageError::Integrity)?;
    let ancestor = root.parent().ok_or(StorageError::Integrity)?;
    create_spool_parent_safe(ancestor, parent).await?;
    // Persist both directory links before a candidate can refer to these bytes.
    tokio::fs::File::open(ancestor).await?.sync_all().await?;
    tokio::fs::File::open(root).await?.sync_all().await?;
    let temp = parent.join(format!(".incoming-{}", uuid::Uuid::new_v4()));
    write_and_commit(bytes, &temp, &final_path, parent).await?;
    super::body_cache::remember(root, &reference, bytes)?;
    Ok(reference)
}
pub async fn put_stream<R: AsyncRead + Unpin>(
    root: &Path,
    scope: &str,
    mut stream: R,
    length: i64,
    hash: &str,
    mime: &str,
) -> Result<BodyRef> {
    anyhow::ensure!(
        length >= 0 && length <= MAX_BODY_BYTES as i64,
        StorageError::Integrity
    );
    let mut bytes = Vec::with_capacity(length as usize);
    (&mut stream)
        .take(length as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        bytes.len() as i64 == length && sha256_hex(&bytes) == hash,
        StorageError::Integrity
    );
    put(root, scope, &bytes, mime).await
}
pub async fn read(root: &Path, reference: &BodyRef) -> Result<Vec<u8>> {
    let path = path(root, reference)?;
    for directory in [root, path.parent().ok_or(StorageError::Integrity)?] {
        let meta = tokio::fs::symlink_metadata(directory)
            .await
            .map_err(|_| StorageError::Missing)?;
        anyhow::ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            StorageError::Integrity
        );
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options
        .open(path)
        .await
        .map_err(|_| StorageError::Missing)?;
    let meta = file.metadata().await?;
    anyhow::ensure!(
        meta.is_file() && meta.len() == reference.size_bytes as u64,
        StorageError::Integrity
    );
    let mut bytes = Vec::with_capacity(reference.size_bytes as usize);
    file.take(reference.size_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        bytes.len() as i64 == reference.size_bytes && sha256_hex(&bytes) == reference.sha256,
        StorageError::Integrity
    );
    super::body_cache::remember(root, reference, &bytes)?;
    Ok(bytes)
}
