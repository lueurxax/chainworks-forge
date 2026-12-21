//! Successful immutable compilation results, without runtime authority or decisions.
use super::RunPlan;
use anyhow::Result;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_ENTRIES: usize = 64;
const MAX_ENCODED_WEIGHT: usize = 16 * 1024 * 1024;
const MAX_ENTRY_WEIGHT: usize = 4 * 1024 * 1024;
const MAX_CONTEXT_BYTES: usize = 4096;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

#[derive(Clone, PartialEq, Eq)]
struct Key {
    workflow: String,
    catalog: String,
    catalog_path: String,
    relative_root: Option<PathBuf>,
    // Context is classified before the mutex; provenance is learned only on success.
    absolute_parent: bool,
    portable_format2: bool,
}

impl Key {
    fn new(workflow: &str, catalog: &str, path: &str) -> Option<Self> {
        if workflow.len().checked_add(catalog.len())? > MAX_ENTRY_WEIGHT
            || path.len() > MAX_CONTEXT_BYTES
        {
            return None;
        }
        let relative_root = if Path::new(path).is_absolute() {
            None
        } else {
            let root = std::env::current_dir().ok()?;
            if root.as_os_str().len() > MAX_CONTEXT_BYTES {
                return None;
            }
            Some(root)
        };
        Some(Self {
            workflow: super::sha256_string(workflow),
            catalog: super::sha256_string(catalog),
            catalog_path: path.to_owned(),
            relative_root,
            absolute_parent: Path::new(path).parent().is_some_and(Path::is_absolute),
            portable_format2: false,
        })
    }

    fn exact_context(&self, other: &Self) -> bool {
        self.workflow == other.workflow && self.catalog == other.catalog
            && self.catalog_path == other.catalog_path && self.relative_root == other.relative_root
    }

    fn eligible_absolute_context(&self) -> bool {
        self.absolute_parent && self.relative_root.is_none()
            && self.catalog_path.len() <= MAX_CONTEXT_BYTES
    }

    fn portable_request(&self, request: &Self) -> bool {
        self.portable_format2 && self.eligible_absolute_context()
            && request.eligible_absolute_context()
            && self.workflow == request.workflow && self.catalog == request.catalog
    }

    fn same_successful_portable_entry(&self, other: &Self) -> bool {
        other.portable_format2 && self.portable_request(other)
    }

    fn learn_after_frozen_success(&mut self, workflow: &str, catalog: &str, plan: &RunPlan) {
        // The sole production caller's closure performs the complete canonical
        // frozen parse, contract validation and compile before this method runs.
        // This is not admission-Plan seeding or an incoming-header capability.
        self.portable_format2 = self.eligible_absolute_context()
            && plan.workflow_snapshot_json == workflow && plan.catalog_snapshot_json == catalog
            && plan.workflow_snapshot_hash == self.workflow && plan.catalog_snapshot_hash == self.catalog
            && serde_json::from_str::<serde_json::Value>(catalog).ok().is_some_and(|value| {
                value.get("catalog_snapshot_format_version").and_then(serde_json::Value::as_u64) == Some(2)
            });
    }

    fn context_weight(&self) -> usize {
        self.workflow.len() + self.catalog.len() + self.catalog_path.len()
            + self.relative_root.as_ref().map_or(0, |root| root.as_os_str().len())
            + std::mem::size_of::<Entry>()
    }
}

struct Entry {
    key: Key,
    plan: Arc<RunPlan>,
    weight: usize,
}

struct Cache {
    entries: VecDeque<Entry>,
    weight: usize,
    max_entries: usize,
    max_weight: usize,
}

impl Cache {
    fn new(max_entries: usize, max_weight: usize) -> Self {
        Self { entries: VecDeque::new(), weight: 0, max_entries, max_weight }
    }

    fn get(&mut self, key: &Key) -> Option<Arc<RunPlan>> {
        let index = self.entries.iter().position(|entry| entry.key.exact_context(key))
            .or_else(|| self.entries.iter().position(|entry| entry.key.portable_request(key)))?;
        let entry = self.entries.remove(index)?;
        let plan = Arc::clone(&entry.plan);
        self.entries.push_back(entry);
        Some(plan)
    }

    // Drop potentially large evicted plans after releasing the shared mutex.
    fn insert(&mut self, entry: Entry) -> Vec<Entry> {
        let mut removed = Vec::new();
        if self.max_entries == 0 || entry.weight > self.max_weight
            || self.entries.iter().any(|old| old.key.exact_context(&entry.key)
                || old.key.same_successful_portable_entry(&entry.key))
        {
            removed.push(entry);
            return removed;
        }
        while self.entries.len() >= self.max_entries || self.weight + entry.weight > self.max_weight {
            let old = self.entries.pop_front().expect("retention budget requires an entry");
            self.weight -= old.weight;
            removed.push(old);
        }
        self.weight += entry.weight;
        self.entries.push_back(entry);
        removed
    }
}

struct EncodedWeight(usize);
impl Write for EncodedWeight {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.checked_add(bytes.len())
            .filter(|weight| *weight <= MAX_ENTRY_WEIGHT)
            .ok_or_else(|| io::Error::other("compiled plan exceeds retention budget"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn weight(key: &Key, plan: &RunPlan) -> Option<usize> {
    // This bounds encoded retention weight, not measured allocator/RSS bytes.
    // Count serialization without retaining another copy of prompt/snapshot bytes.
    let mut counter = EncodedWeight(key.context_weight());
    serde_json::to_writer(&mut counter, plan).ok()?;
    Some(counter.0)
}

pub(super) fn compile(
    workflow: &str,
    catalog: &str,
    path: &str,
    compile: impl FnOnce() -> Result<RunPlan>,
) -> Result<RunPlan> {
    let Some(mut key) = Key::new(workflow, catalog, path) else { return compile(); };
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::new(MAX_ENTRIES, MAX_ENCODED_WEIGHT)));
    let hit = cache.lock().ok().and_then(|mut cache| cache.get(&key));
    if let Some(plan) = hit {
        return Ok((*plan).clone());
    }
    // Neither compilation nor cloning/eviction destruction holds the cache mutex.
    // Concurrent misses may compile independently; only successful results enter.
    let plan = compile()?;
    key.learn_after_frozen_success(workflow, catalog, &plan);
    if let Some(weight) = weight(&key, &plan) {
        let entry = Entry { key, plan: Arc::new(plan.clone()), weight };
        let removed = cache.lock().ok().map(|mut cache| cache.insert(entry));
        drop(removed);
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Entry {
        let (workflow, catalog) = super::super::snapshot_plan_cache_tests::snapshots(name);
        let path = "/missing/cache-retention/agents.yaml";
        let plan = super::super::compile_from_snapshot_json_uncached(&workflow, &catalog, path).unwrap();
        let key = Key::new(&workflow, &catalog, path).unwrap();
        let weight = weight(&key, &plan).unwrap();
        Entry { key, plan: Arc::new(plan), weight }
    }

    #[test]
    fn entry_limit_evicts_the_least_recently_used_compiled_plan() {
        let (a, b, c) = (entry("retention-a"), entry("retention-b"), entry("retention-c"));
        let (ka, kb, kc, unit) = (a.key.clone(), b.key.clone(), c.key.clone(), a.weight);
        assert_eq!(a.weight, b.weight);
        assert_eq!(b.weight, c.weight);
        let mut cache = Cache::new(2, 3 * unit);
        assert!(cache.insert(a).is_empty());
        assert!(cache.insert(b).is_empty());
        assert!(cache.get(&ka).is_some());
        let removed = cache.insert(c);
        assert_eq!(removed.len(), 1);
        assert!(removed[0].key == kb);
        assert!(cache.get(&kb).is_none());
        assert!(cache.get(&ka).is_some() && cache.get(&kc).is_some());
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.weight, 2 * unit);
    }

    #[test]
    fn encoded_budget_and_duplicate_keys_do_not_expand_retention() {
        let (a, b) = (entry("retention-d"), entry("retention-e"));
        let (ka, kb, unit) = (a.key.clone(), b.key.clone(), a.weight);
        assert_eq!(a.weight, b.weight);
        let mut cache = Cache::new(8, 2 * unit - 1);
        assert!(cache.insert(a).is_empty());
        assert_eq!(cache.insert(b).len(), 1);
        assert!(cache.get(&ka).is_none());
        assert!(cache.get(&kb).is_some());
        assert_eq!(cache.insert(entry("retention-e")).len(), 1);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.weight, unit);
        let mut too_small = Cache::new(8, unit - 1);
        assert_eq!(too_small.insert(entry("retention-d")).len(), 1);
        assert!(too_small.entries.is_empty() && too_small.weight == 0);
    }

    #[test]
    fn relative_context_is_recorded_and_oversized_keys_are_not_retained() {
        let relative = Key::new("{}", "{}", "agents.yaml").unwrap();
        assert_eq!(relative.relative_root, Some(std::env::current_dir().unwrap()));
        assert_eq!(Key::new("{}", "{}", "/missing/agents.yaml").unwrap().relative_root, None);
        assert!(Key::new(&"x".repeat(MAX_ENTRY_WEIGHT + 1), "{}", "agents.yaml").is_none());
        assert!(Key::new("{}", "{}", &"x".repeat(MAX_CONTEXT_BYTES + 1)).is_none());
    }
}

#[cfg(test)]
#[path = "snapshot_portable_plan_tests.rs"]
mod portable_tests;
