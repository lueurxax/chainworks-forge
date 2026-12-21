//! Verified immutable bytes used only by internal transaction validation.
//! Cache lookup performs no filesystem or network operation.
use super::{
    bodies::{self, BodyRef},
    StorageError,
};
use crate::evidence_spool::sha256_hex;
use anyhow::Result;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 1024;
type Key = (PathBuf, String, String);
struct Entry {
    bytes: Arc<[u8]>,
    used: u64,
    pins: usize,
}
#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
tokio::task_local! {
    static PREFLIGHT: RefCell<BTreeMap<Key, Pin>>;
    static EXTERNAL_READS: bool;
}

/// A preflight's verified working set remains inside the cache's hard byte and
/// entry limits. Writers retain this lease, not the external-read capability.
pub struct ValidationLease {
    _pins: BTreeMap<Key, Pin>,
}
pub struct Pin {
    key: Key,
}
impl Drop for Pin {
    fn drop(&mut self) {
        if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() {
            if let Some(entry) = cache.entries.get_mut(&self.key) {
                entry.pins = entry.pins.saturating_sub(1);
            }
        }
    }
}
pub fn in_preflight() -> bool {
    EXTERNAL_READS.try_with(|allowed| *allowed).unwrap_or(false)
}
pub fn capturing() -> bool {
    PREFLIGHT.try_with(|_| ()).is_ok()
}
pub async fn preflight<T>(future: impl Future<Output = Result<T>>) -> Result<(T, ValidationLease)> {
    capture_future(EXTERNAL_READS.scope(true, future)).await
}
/// Preparation captures durable output pins, but has no external-read
/// capability for transaction validators, including its metadata writer calls.
pub async fn preparation<T>(
    future: impl Future<Output = Result<T>>,
) -> Result<(T, ValidationLease)> {
    capture_future(future).await
}
async fn capture_future<T>(
    future: impl Future<Output = Result<T>>,
) -> Result<(T, ValidationLease)> {
    PREFLIGHT
        .scope(RefCell::new(BTreeMap::new()), async {
            let value = future.await?;
            let pins = PREFLIGHT.with(|pins| std::mem::take(&mut *pins.borrow_mut()));
            Ok((value, ValidationLease { _pins: pins }))
        })
        .await
}
fn capture(pin: Pin) {
    let _ = PREFLIGHT.try_with(|pins| {
        pins.borrow_mut().entry(pin.key.clone()).or_insert(pin);
    });
}
pub fn pin(root: &Path, reference: &BodyRef) -> Result<Pin> {
    let key = key(root, reference)?;
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?;
    pin_locked(&mut cache, key, reference)
}
fn pin_locked(cache: &mut Cache, key: Key, reference: &BodyRef) -> Result<Pin> {
    let entry = cache
        .entries
        .get_mut(&key)
        .ok_or(StorageError::Unavailable)?;
    anyhow::ensure!(
        entry.bytes.len() as i64 == reference.size_bytes,
        StorageError::Integrity
    );
    entry.pins = entry.pins.checked_add(1).ok_or(StorageError::Unavailable)?;
    Ok(Pin { key })
}
pub fn read_for_validation(root: &Path, reference: &BodyRef) -> Result<Arc<[u8]>> {
    let pin = pin(root, reference)?;
    let bytes = read(root, reference)?;
    if capturing() {
        capture(pin);
    }
    Ok(bytes)
}
/// Local P117 objects keep their existing hash-only identity, in a distinct
/// database-object namespace. This never aliases a scoped PostgreSQL body.
pub fn local_reference(hash: &str, size: i64) -> BodyRef {
    BodyRef {
        access_scope_id: "p117-local-workflow-object-v1".into(),
        sha256: hash.into(),
        size_bytes: size,
        mime_type: "text/plain; charset=utf-8".into(),
    }
}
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
    let key = key(root, reference)?;
    anyhow::ensure!(
        bytes.len() as i64 == reference.size_bytes && sha256_hex(bytes) == reference.sha256,
        StorageError::Integrity
    );
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?;
    remember_locked(&mut cache, &key, bytes)?;
    if capturing() {
        // Do not allow eviction between installing a body and pinning it.
        // A duplicate capture drops a Pin and must run outside this lock.
        let pin = pin_locked(&mut cache, key, reference)?;
        drop(cache);
        capture(pin);
    }
    Ok(())
}
fn remember_locked(cache: &mut Cache, key: &Key, bytes: &[u8]) -> Result<()> {
    cache.clock = cache.clock.wrapping_add(1);
    let clock = cache.clock;
    if let Some(entry) = cache.entries.get_mut(key) {
        entry.used = clock;
        return Ok(());
    }
    while cache.bytes.saturating_add(bytes.len()) > MAX_CACHE_BYTES
        || cache.entries.len() >= MAX_CACHE_ENTRIES
    {
        let victim = cache
            .entries
            .iter()
            .filter(|(_, entry)| entry.pins == 0)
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
        key.clone(),
        Entry {
            bytes: Arc::from(bytes),
            used: clock,
            pins: 0,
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

#[cfg(test)]
mod validation_pin_tests {
    use super::*;

    #[test]
    #[ignore = "isolated global cache pressure proof; run with one test thread"]
    fn review_storage_validation_pins_enforce_capacity_without_evicting_working_set() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let mut pins = Vec::new();
        let mut references = Vec::new();
        for i in 0..=MAX_CACHE_ENTRIES {
            let reference = BodyRef {
                access_scope_id: format!("pinned-{i}"),
                sha256: sha256_hex(b"x"),
                size_bytes: 1,
                mime_type: "text/plain".into(),
            };
            if remember(root.path(), &reference, b"x").is_err() {
                break;
            }
            pins.push(pin(root.path(), &reference)?);
            references.push(reference);
        }
        assert!(!pins.is_empty() && pins.len() <= MAX_CACHE_ENTRIES);
        let extra = BodyRef {
            access_scope_id: "overflow".into(),
            sha256: sha256_hex(b"y"),
            size_bytes: 1,
            mime_type: "text/plain".into(),
        };
        assert!(
            remember(root.path(), &extra, b"y").is_err(),
            "fully pinned cache must report overload"
        );
        assert_eq!(&*read(root.path(), &references[0])?, b"x");
        {
            let cache = CACHE.get_or_init(Default::default).lock().unwrap();
            assert!(cache.bytes <= MAX_CACHE_BYTES && cache.entries.len() <= MAX_CACHE_ENTRIES);
        }
        drop(pins.pop());
        remember(root.path(), &extra, b"y")?;
        assert_eq!(&*read(root.path(), &extra)?, b"y");
        if pins.len() > 1 {
            assert_eq!(&*read(root.path(), &references[0])?, b"x");
        }
        Ok(())
    }
}
