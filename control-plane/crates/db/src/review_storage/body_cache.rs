//! Verified immutable bytes used only by internal transaction validation.
//! Cache lookup performs no filesystem or network operation.
use super::{
    bodies::{self, BodyRef},
    StorageError,
};
use crate::evidence_spool::sha256_hex;
use anyhow::Result;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 1024;
type Key = (PathBuf, String, String);
struct Entry {
    bytes: Arc<[u8]>,
    used: u64,
}
#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
fn key(root: &Path, reference: &BodyRef) -> Result<Key> {
    // Reuse pure reference validation; constructing a path does not access it.
    let _ = bodies::path(root, reference)?;
    Ok((
        root.to_owned(),
        reference.access_scope_id.clone(),
        reference.sha256.clone(),
    ))
}
pub fn remember(root: &Path, reference: &BodyRef, bytes: &[u8]) -> Result<()> {
    anyhow::ensure!(
        bytes.len() as i64 == reference.size_bytes && sha256_hex(bytes) == reference.sha256,
        StorageError::Integrity
    );
    let key = key(root, reference)?;
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?;
    cache.clock = cache.clock.wrapping_add(1);
    let clock = cache.clock;
    if let Some(entry) = cache.entries.get_mut(&key) {
        entry.used = clock;
        return Ok(());
    }
    while cache.bytes.saturating_add(bytes.len()) > MAX_CACHE_BYTES
        || cache.entries.len() >= MAX_CACHE_ENTRIES
    {
        let victim = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.used)
            .map(|(key, _)| key.clone())
            .ok_or(StorageError::Unavailable)?;
        let removed = cache
            .entries
            .remove(&victim)
            .ok_or(StorageError::Unavailable)?;
        cache.bytes = cache.bytes.saturating_sub(removed.bytes.len());
    }
    cache.bytes += bytes.len();
    cache.entries.insert(
        key,
        Entry {
            bytes: Arc::from(bytes),
            used: clock,
        },
    );
    Ok(())
}
pub fn contains(root: &Path, reference: &BodyRef) -> bool {
    let Ok(key) = key(root, reference) else {
        return false;
    };
    CACHE
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|cache| {
            cache
                .entries
                .get(&key)
                .map(|entry| entry.bytes.len() as i64 == reference.size_bytes)
        })
        .unwrap_or(false)
}
pub fn read(root: &Path, reference: &BodyRef) -> Result<Arc<[u8]>> {
    let key = key(root, reference)?;
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?;
    cache.clock = cache.clock.wrapping_add(1);
    let clock = cache.clock;
    let entry = cache
        .entries
        .get_mut(&key)
        .ok_or(StorageError::Unavailable)?;
    anyhow::ensure!(
        entry.bytes.len() as i64 == reference.size_bytes,
        StorageError::Integrity
    );
    entry.used = clock;
    Ok(entry.bytes.clone())
}
