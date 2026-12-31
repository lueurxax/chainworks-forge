//! Scope-qualified body identity for validation and recovery. The same bytes
//! in different scopes have independent lifetimes. PostgreSQL publication
//! uses the path as a cache namespace without creating a second body file.
use super::StorageError;
use crate::evidence_spool::{create_spool_parent_safe, sha256_hex, write_and_commit};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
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

pub async fn root_for_conn(conn: &mut PgConnection) -> Result<PathBuf> {
    Ok(crate::session_store::connection::connection_objects(conn).await?.join("review-bodies"))
}

pub fn path(root: &Path, reference: &BodyRef) -> Result<PathBuf> {
    anyhow::ensure!(
        !reference.access_scope_id.is_empty()
            && reference.access_scope_id.len() <= 4096
            && reference.mime_type.len() <= 256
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
/// The blocking worker owns both the shared candidate lock and a bounded I/O
/// slot until the no-clobber installation and directory fsync physically end.
/// Dropping the asynchronous waiter cannot permit a racing collector to finish.
pub(crate) async fn put_prepared(
    root: &Path,
    reference: &BodyRef,
    bytes: &[u8],
    owner: &std::sync::Arc<crate::lock_file::LockFile>,
) -> Result<()> {
    use std::{fs::File, io::Write};
    static WRITES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let permit = tokio::time::timeout(super::REMOTE_DEADLINE, WRITES.acquire())
        .await
        .map_err(|_| StorageError::Unavailable)??;
    let final_path = path(root, reference)?;
    anyhow::ensure!(
        bytes.len() as i64 == reference.size_bytes && sha256_hex(bytes) == reference.sha256,
        StorageError::Integrity
    );
    let parent = final_path
        .parent()
        .ok_or(StorageError::Integrity)?
        .to_path_buf();
    let ancestor = root.parent().ok_or(StorageError::Integrity)?.to_path_buf();
    create_spool_parent_safe(&ancestor, &parent).await?;
    let root_dir = root.to_path_buf();
    let guard = owner.clone();
    let owned = bytes.to_owned();
    #[cfg(test)]
    let pause = super::publication::physical_pause::take(&reference.access_scope_id);
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _ownership = (guard, permit);
        #[cfg(test)]
        if let Some(pause) = pause {
            pause.block();
        }
        File::open(ancestor)?.sync_all()?;
        File::open(root_dir)?.sync_all()?;
        let mut temp = tempfile::Builder::new()
            .prefix(".incoming-")
            .tempfile_in(&parent)?;
        temp.write_all(&owned)?;
        temp.as_file().sync_all()?;
        match std::fs::hard_link(temp.path(), &final_path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                use std::io::Read;
                use std::os::unix::fs::OpenOptionsExt;
                let mut existing = File::options()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&final_path)?;
                let metadata = existing.metadata()?;
                anyhow::ensure!(
                    metadata.is_file() && metadata.len() == owned.len() as u64,
                    StorageError::Integrity
                );
                let mut buffer = [0; 65536];
                for chunk in owned.chunks(buffer.len()) {
                    existing.read_exact(&mut buffer[..chunk.len()])?;
                    anyhow::ensure!(&buffer[..chunk.len()] == chunk, StorageError::Integrity);
                }
            }
            Err(error) => return Err(error.into()),
        }
        temp.close()?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })
    .await??;
    super::body_cache::remember(root, reference, bytes)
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
