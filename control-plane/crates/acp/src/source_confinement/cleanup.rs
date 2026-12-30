//! One cleanup worker is admitted before creating a launchable runtime. Once a
//! child can exist, enqueueing its drain never depends on creating another thread.
use anyhow::{ensure, Context, Result};
use domain::ids::AgentExecutionId;
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

pub(super) struct DrainPlan {
    pub root: PathBuf,
    pub directories: Vec<(PathBuf, u64, u64)>,
    pub scope_id: String,
    pub label: AgentExecutionId,
    pub custody_key: Option<[u8; 32]>,
    pub launched: AtomicBool,
    pub empty: AtomicBool,
}

impl DrainPlan {
    pub fn verify(&self, removing: bool) -> Result<()> {
        for (dir, dev, ino) in &self.directories {
            let metadata = match fs::symlink_metadata(dir) {
                Ok(metadata) => metadata,
                Err(error) if removing && error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            ensure!(
                metadata.is_dir()
                    && metadata.dev() == *dev
                    && metadata.ino() == *ino
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.mode() & 0o7777 == 0o700
                    && dir.canonicalize()? == *dir,
                "source_private_layout_changed"
            );
        }
        Ok(())
    }
    fn attempt(&self, remove: bool) -> Result<()> {
        if self.launched.load(Ordering::Acquire) && !self.empty.load(Ordering::Acquire) {
            let uid = unsafe { libc::geteuid() };
            if !crate::p114_lifetime::tree_is_empty(self.label, uid) {
                super::native::terminate_members(self.label)?;
                anyhow::bail!("source_drain_awaiting_empty_inventory");
            }
            self.empty.store(true, Ordering::Release);
        }
        if remove {
            self.verify(true)?;
            if let Some(key) = &self.custody_key {
                return super::restart::remove_owned_creation(self, key);
            }
            // Standalone runtimes have no persistent creation intent.
            for (dir, _, _) in self.directories.iter().skip(1) {
                allow_absent(fs::remove_dir_all(dir))?;
            }
            allow_absent(fs::remove_file(self.root.join(super::restart::MARKER)))?;
            allow_absent(fs::remove_dir(&self.root))?;
        }
        Ok(())
    }
}

fn allow_absent(outcome: std::io::Result<()>) -> Result<()> {
    match outcome {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow::Error::new(error).context("source_runtime_removal_incomplete")),
    }
}

/// Captured by the trusted creator before launch; diagnostic/recovery data only.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SourceCleanupManifest {
    pub version: u32,
    pub scope_id: String,
    pub lifetime_label: AgentExecutionId,
    pub runtime_root: PathBuf,
    pub controller: super::SourceProcessIdentity,
    pub directories: Vec<SourceDirectoryIdentity>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct SourceDirectoryIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}
/// Read-only in-process diagnostic. Startup reconciliation owns scopes left by
/// a terminated daemon and must independently validate their durable records.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SourceDrainStatus {
    pub scope_id: String,
    pub lifetime_label: AgentExecutionId,
    pub runtime_root: PathBuf,
    pub removal_requested: bool,
    pub failed_attempts: u64,
    pub last_failure: Option<String>,
}
struct Pending {
    plan: Arc<DrainPlan>,
    remove: bool,
    attempts: u64,
    failure: Option<String>,
    due: Instant,
}
#[derive(Default)]
pub(super) struct Supervisor {
    pending: Mutex<HashMap<AgentExecutionId, Pending>>,
    changed: Condvar,
}
static SUPERVISOR: Mutex<Option<Arc<Supervisor>>> = Mutex::new(None);

pub fn pending_source_drains() -> Vec<SourceDrainStatus> {
    SUPERVISOR
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.statuses())
        .unwrap_or_default()
}

impl Supervisor {
    pub fn get() -> Result<Arc<Self>> {
        let mut installed = SUPERVISOR.lock().unwrap();
        if let Some(worker) = installed.as_ref() {
            return Ok(worker.clone());
        }
        let worker = Arc::new(Self::default());
        let background = worker.clone();
        std::thread::Builder::new()
            .name("source-runtime-drains".into())
            .spawn(move || background.run())
            .context("source_drain_worker_unavailable")?;
        *installed = Some(worker.clone());
        Ok(worker)
    }
    pub fn schedule(&self, plan: &Arc<DrainPlan>, remove: bool) {
        let mut pending = self.pending.lock().unwrap();
        let entry = pending.entry(plan.label).or_insert_with(|| Pending {
            plan: plan.clone(),
            remove,
            attempts: 0,
            failure: None,
            due: Instant::now(),
        });
        if remove && !entry.remove {
            entry.remove = true;
            entry.due = Instant::now();
        }
        self.changed.notify_one();
    }
    fn statuses(&self) -> Vec<SourceDrainStatus> {
        self.pending
            .lock()
            .unwrap()
            .values()
            .map(|p| SourceDrainStatus {
                scope_id: p.plan.scope_id.clone(),
                lifetime_label: p.plan.label,
                runtime_root: p.plan.root.clone(),
                removal_requested: p.remove,
                failed_attempts: p.attempts,
                last_failure: p.failure.clone(),
            })
            .collect()
    }
    fn next(&self) -> (Arc<DrainPlan>, bool) {
        let mut pending = self.pending.lock().unwrap();
        loop {
            let Some(entry) = pending.values().min_by_key(|p| p.due) else {
                pending = self.changed.wait(pending).unwrap();
                continue;
            };
            let wait = entry.due.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return (entry.plan.clone(), entry.remove);
            }
            pending = self.changed.wait_timeout(pending, wait).unwrap().0;
        }
    }
    fn complete_attempt(&self, plan: &DrainPlan, remove: bool, result: Result<()>) {
        let mut pending = self.pending.lock().unwrap();
        let entry = pending
            .get_mut(&plan.label)
            .expect("only this worker removes jobs");
        match result {
            Ok(()) if entry.remove == remove => {
                pending.remove(&plan.label);
            }
            Ok(()) => {
                entry.due = Instant::now();
            }
            Err(error) => {
                entry.attempts = entry.attempts.saturating_add(1);
                let reason = error.to_string();
                if entry.failure.as_deref() != Some(&reason) || entry.attempts.is_power_of_two() {
                    tracing::warn!(scope_id=%plan.scope_id, attempts=entry.attempts, %reason,"Source runtime drain pending");
                }
                entry.failure = Some(reason);
                // Promptly retry a transient kernel race, then keep the obligation
                // eligible at a bounded interval for the lifetime of the controller.
                let exponent = entry.attempts.saturating_sub(1).min(6) as u32;
                entry.due = Instant::now() + Duration::from_millis((100u64 << exponent).min(5000));
            }
        }
    }
    fn run_one(
        &self,
        attempt: impl FnOnce(&DrainPlan, bool) -> Result<()> + std::panic::UnwindSafe,
    ) {
        let (plan, remove) = self.next();
        let result = std::panic::catch_unwind(|| attempt(&plan, remove))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("source_drain_attempt_interrupted")));
        self.complete_attempt(&plan, remove, result);
    }
    fn run(&self) {
        loop {
            self.run_one(DrainPlan::attempt);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[test]
    fn transient_native_inventory_error_stays_visible_and_retries_on_worker() {
        let supervisor = Arc::new(Supervisor::default());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let label = AgentExecutionId::new();
        let plan = Arc::new(DrainPlan {
            root,
            scope_id: "owned-inventory".into(),
            label,
            custody_key: None,
            directories: vec![],
            launched: AtomicBool::new(true),
            empty: AtomicBool::new(false),
        });
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        let worker = supervisor.clone();
        let thread = std::thread::spawn(move || {
            worker.run_one(|_, _| {
                assert_ne!(std::thread::current().id(), caller);
                anyhow::bail!("source_drain_inventory_unavailable")
            });
            failed_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
            // Unrelated processes that keep starting can leave an inventory
            // unsettled, so one attempt may not be enough. Like the real
            // worker, repeat the real attempt until the drain is complete.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !worker.statuses().is_empty() {
                assert!(Instant::now() < deadline, "{:?}", worker.statuses());
                worker.run_one(DrainPlan::attempt);
            }
        });
        supervisor.schedule(&plan, false);
        failed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let visible = supervisor.statuses().pop().unwrap();
        assert_eq!(visible.lifetime_label, label);
        assert_eq!(visible.failed_attempts, 1);
        assert_eq!(
            visible.last_failure.as_deref(),
            Some("source_drain_inventory_unavailable")
        );
        resume_tx.send(()).unwrap();
        thread.join().unwrap();
        assert!(supervisor.statuses().is_empty());
        assert!(plan.empty.load(Ordering::Acquire), "a real inventory must confirm the empty tree");
    }
}
