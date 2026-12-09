/// P089 Temporary Artifact Inventory — scanner infrastructure.
///
/// Read-only, descriptor-relative no-follow traversal with permit guards,
/// cooperative cancellation, device-boundary enforcement, cycle detection,
/// and bounded partial errors.
/// No deletion, cleanup, persistence, migration, or mutation of any kind.
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use domain::temp_artifact_inventory::{
    compute_path_hash, compute_path_hash_short, ByteCountString, DryRunRecommendation,
    EnabledState, InventoryErrorCode, InventoryMode, InventoryStatus, LifecycleClassification,
    MutationGuardStatus, RootKind, TempArtifactDryRun, TempArtifactDryRunMutationGuard,
    TempArtifactError, TempArtifactInventoryPayload, TempArtifactLimitsApplied,
    TempArtifactMutationGuard, TempArtifactRow, TempArtifactSummary,
    SCAN_CANCEL_CHECK_INTERVAL_ENTRIES, SCAN_CANCEL_CHECK_INTERVAL_MS, SCAN_CONTEXT_PERMIT_MAX,
    SCAN_GLOBAL_PERMIT_MAX, SCAN_MAX_DIR_DEPTH, SCAN_MAX_PATH_BYTES, SCAN_MAX_VISITED_DIRS,
    SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD, SCAN_PARTIAL_ERRORS_MAX_PER_ROW,
    TEMP_ARTIFACT_DRY_RUN_SCHEMA_VERSION, TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION,
};

// ── Descriptor-relative no-follow helpers (SEC-P089-HIGH-001) ────────────────

const SCAN_MAX_TOTAL_ENTRIES: usize = 100_000;
const DIR_OPEN_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NONBLOCK;

struct OwnedFd(RawFd);

impl OwnedFd {
    fn new(fd: RawFd) -> Self {
        Self(fd)
    }

    fn raw(&self) -> RawFd {
        self.0
    }

    fn into_raw(self) -> RawFd {
        let fd = self.0;
        std::mem::forget(self);
        fd
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe { libc::close(self.0) };
        }
    }
}

/// RAII wrapper for a `*mut libc::DIR` obtained via `fdopendir`.
struct OwnedDir(*mut libc::DIR);

impl Drop for OwnedDir {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { libc::closedir(self.0) };
        }
    }
}

// SAFETY: OwnedDir is used only on the thread that opened it; never shared.
unsafe impl Send for OwnedDir {}

struct DirStream {
    dir: OwnedDir,
}

impl DirStream {
    fn from_fd(fd: OwnedFd) -> io::Result<Self> {
        let raw_fd = fd.into_raw();
        let dir_ptr = unsafe { libc::fdopendir(raw_fd) };
        if dir_ptr.is_null() {
            unsafe { libc::close(raw_fd) };
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            dir: OwnedDir(dir_ptr),
        })
    }

    fn fd(&self) -> RawFd {
        unsafe { libc::dirfd(self.dir.0) }
    }

    fn next_name(&mut self) -> Option<Vec<u8>> {
        loop {
            let entry_ptr = unsafe { libc::readdir(self.dir.0) };
            if entry_ptr.is_null() {
                return None;
            }
            let name_bytes: Vec<u8> = unsafe {
                let cstr = std::ffi::CStr::from_ptr((*entry_ptr).d_name.as_ptr());
                cstr.to_bytes().to_vec()
            };
            if name_bytes != b"." && name_bytes != b".." {
                return Some(name_bytes);
            }
        }
    }
}

fn bytes_to_cstring(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } == 0 {
        Ok(stat)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn fstatat_child_flags(
    parent_fd: RawFd,
    name: &[u8],
    flags: libc::c_int,
) -> io::Result<libc::stat> {
    let c_name = bytes_to_cstring(name)?;
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(parent_fd, c_name.as_ptr(), &mut stat, flags) } == 0 {
        Ok(stat)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn fstatat_child(parent_fd: RawFd, name: &[u8]) -> io::Result<libc::stat> {
    fstatat_child_flags(parent_fd, name, libc::AT_SYMLINK_NOFOLLOW)
}

/// Follow-stat (metadata only, no fd opened) used exclusively to distinguish
/// symlinked directories from symlinked files without opening/descending targets.
fn fstatat_child_follow(parent_fd: RawFd, name: &[u8]) -> io::Result<libc::stat> {
    fstatat_child_flags(parent_fd, name, 0)
}

fn stat_is_dir(stat: &libc::stat) -> bool {
    (stat.st_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR
}

fn stat_is_symlink(stat: &libc::stat) -> bool {
    (stat.st_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFLNK
}

fn stat_size(stat: &libc::stat) -> u64 {
    u64::try_from(stat.st_size).unwrap_or(0)
}

fn stat_dev(stat: &libc::stat) -> u64 {
    stat.st_dev as u64
}

fn stat_ino(stat: &libc::stat) -> u64 {
    stat.st_ino as u64
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android"
))]
fn stat_mtime(stat: &libc::stat) -> Option<String> {
    chrono::DateTime::<Utc>::from_timestamp(stat.st_mtime, stat.st_mtime_nsec as u32)
        .map(|dt| dt.to_rfc3339())
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android"
)))]
fn stat_mtime(_stat: &libc::stat) -> Option<String> {
    None
}

fn open_child_dir_at(parent_fd: RawFd, name: &[u8]) -> io::Result<OwnedFd> {
    let c_name = bytes_to_cstring(name)?;
    let fd = unsafe { libc::openat(parent_fd, c_name.as_ptr(), DIR_OPEN_FLAGS) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = OwnedFd::new(fd);
    if stat_is_dir(&fstat_fd(owned.raw())?) {
        Ok(owned)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opened child is not a directory",
        ))
    }
}

fn open_absolute_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scan root must be absolute",
        ));
    }

    let root_path = CString::new("/").expect("literal has no nul");
    let root_fd = unsafe {
        libc::open(
            root_path.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NONBLOCK,
        )
    };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut current = OwnedFd::new(root_fd);

    for component in path.components() {
        match component {
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            std::path::Component::Normal(os) => {
                // Explicit symlink check preserves ELOOP for symlink-escape detection.
                if stat_is_symlink(&fstatat_child(current.raw(), os.as_bytes())?) {
                    return Err(io::Error::from_raw_os_error(libc::ELOOP));
                }
                current = open_child_dir_at(current.raw(), os.as_bytes())?;
            }
            std::path::Component::ParentDir | std::path::Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid scan root component",
                ));
            }
        }
    }

    Ok(current)
}

fn terminal_scan_status(deadline: Instant, cancelled: &AtomicBool) -> Option<InventoryStatus> {
    if Instant::now() >= deadline {
        Some(InventoryStatus::Timeout)
    } else if cancelled.load(Ordering::Relaxed) || GLOBAL_SHUTDOWN_REQUESTED.load(Ordering::Relaxed)
    {
        Some(InventoryStatus::Cancelled)
    } else {
        None
    }
}

fn admitted_device_ids(root_kind: RootKind, root_dev: u64) -> HashSet<u64> {
    let mut devices = HashSet::from([root_dev]);
    if root_kind != RootKind::DiagnosticTestRoot {
        return devices;
    }
    for configured_root in std::env::var("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS")
        .unwrap_or_default()
        .split(':')
        .filter(|value| !value.is_empty())
    {
        let path = Path::new(configured_root);
        if path.is_absolute() {
            if let Ok(metadata) = std::fs::metadata(path) {
                devices.insert(metadata.dev());
            }
        }
    }
    devices
}

// ── Permit infrastructure ─────────────────────────────────────────────────────

static GLOBAL_SCAN_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static CONTEXT_SEMAPHORES: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> = OnceLock::new();
static GLOBAL_SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static SCAN_EXECUTION_TEST_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

#[cfg(test)]
fn scan_execution_test_lock() -> std::sync::MutexGuard<'static, ()> {
    SCAN_EXECUTION_TEST_MUTEX
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Signals all in-progress scans to stop at their next cancellation check interval.
pub fn request_global_shutdown() {
    GLOBAL_SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
}

/// True once `request_global_shutdown()` has been called.
pub fn is_global_shutdown_requested() -> bool {
    GLOBAL_SHUTDOWN_REQUESTED.load(Ordering::Relaxed)
}

/// Waits until every admitted scan has released its global permit.
pub async fn drain_global_scan_permits() -> Result<(), tokio::sync::AcquireError> {
    let permits = global_scan_semaphore()
        .acquire_many_owned(SCAN_GLOBAL_PERMIT_MAX as u32)
        .await?;
    drop(permits);
    Ok(())
}

fn global_scan_semaphore() -> Arc<Semaphore> {
    GLOBAL_SCAN_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(SCAN_GLOBAL_PERMIT_MAX)))
        .clone()
}

/// Looks up (or creates) the context's semaphore and acquires one permit under
/// one held lock so `retain()` cannot race a concurrent first acquire (SR-MEDIUM-003).
fn get_or_create_context_semaphore_and_acquire(
    context_key: &str,
) -> Result<OwnedSemaphorePermit, ScanPermitError> {
    let pool = CONTEXT_SEMAPHORES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = pool.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, sem| sem.available_permits() < SCAN_CONTEXT_PERMIT_MAX);
    let sem = map
        .entry(context_key.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(SCAN_CONTEXT_PERMIT_MAX)))
        .clone();
    sem.try_acquire_owned()
        .map_err(|_| ScanPermitError::ResourceExhausted)
}

/// RAII permit guard: holds one context permit and one global permit.
pub struct ScanPermitGuard {
    _context_permit: OwnedSemaphorePermit,
    _global_permit: OwnedSemaphorePermit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScanPermitError {
    ResourceExhausted,
}

impl ScanPermitGuard {
    /// Acquires context permit then global permit (non-blocking).
    pub fn try_acquire(context_key: &str) -> Result<Self, ScanPermitError> {
        if is_global_shutdown_requested() {
            return Err(ScanPermitError::ResourceExhausted);
        }
        let context_permit = get_or_create_context_semaphore_and_acquire(context_key)?;
        let global_permit = global_scan_semaphore()
            .try_acquire_owned()
            .map_err(|_| ScanPermitError::ResourceExhausted)?;
        Ok(Self {
            _context_permit: context_permit,
            _global_permit: global_permit,
        })
    }
}

// ── Scan types ────────────────────────────────────────────────────────────────

pub struct ScanRootTarget {
    pub path: PathBuf,
    pub root_kind: RootKind,
}

pub struct ScanRow {
    pub path_display: String,
    pub path_hash: String,
    pub path_hash_short: String,
    pub correlation_key: String,
    pub root_kind: RootKind,
    pub lifecycle_classification: LifecycleClassification,
    pub dry_run_recommendation: Option<DryRunRecommendation>,
    pub estimated_size_bytes: String,
    pub last_touched_at: Option<String>,
    pub status_token: String,
    pub generated_at: String,
    pub partial_errors: Vec<String>,
}

pub struct ScanError {
    pub code: InventoryErrorCode,
    pub message: String,
    pub root_kind: Option<RootKind>,
    pub phase: Option<&'static str>,
}

pub struct ScanResult {
    pub status: InventoryStatus,
    pub generated_at: String,
    pub rows: Vec<ScanRow>,
    pub errors: Vec<ScanError>,
    pub summary_estimated_bytes: u64,
    pub truncated: bool,
    pub error_count_observed: usize,
}

struct ScanAccumulator<'a> {
    root_kind: RootKind,
    allowed_device_ids: HashSet<u64>,
    deadline: Instant,
    cancelled: &'a AtomicBool,
    now_ts: String,
    rows: Vec<ScanRow>,
    errors: Vec<ScanError>,
    status: InventoryStatus,
    total_bytes: u64,
    entry_count: usize,
    last_check: Instant,
    seen_short_hashes: Vec<String>,
    visited_dirs: HashSet<(u64, u64)>,
    reported_duplicate_dirs: HashSet<(u64, u64)>,
    error_count_observed: usize,
}

impl<'a> ScanAccumulator<'a> {
    fn add_bounded_error(&mut self, code: InventoryErrorCode) {
        self.error_count_observed += 1;
        if self.errors.len() < SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD {
            self.errors.push(ScanError {
                code,
                message: "<redacted>".to_string(),
                root_kind: Some(self.root_kind),
                phase: None,
            });
        }
        if self.status == InventoryStatus::Complete {
            self.status = InventoryStatus::Partial;
        }
    }

    fn check_terminal(&mut self, phase: &'static str) -> bool {
        let Some(terminal) = terminal_scan_status(self.deadline, self.cancelled) else {
            return false;
        };
        self.status = terminal;
        add_terminal_error(
            &mut self.errors,
            terminal,
            phase,
            Some(self.root_kind),
            &mut self.error_count_observed,
        );
        true
    }

    fn tick_entry(&mut self) -> Result<bool, ()> {
        self.entry_count += 1;
        if self.entry_count > SCAN_MAX_TOTAL_ENTRIES {
            self.add_bounded_error(InventoryErrorCode::SizeEstimationFailed);
            return Err(());
        }
        if self.entry_count % SCAN_CANCEL_CHECK_INTERVAL_ENTRIES == 0
            || self.last_check.elapsed() >= Duration::from_millis(SCAN_CANCEL_CHECK_INTERVAL_MS)
        {
            self.last_check = Instant::now();
            return Ok(terminal_scan_status(self.deadline, self.cancelled).is_some());
        }
        Ok(false)
    }

    fn open_checked_child(
        &mut self,
        parent_fd: RawFd,
        name: &[u8],
    ) -> Option<(libc::stat, Option<OwnedFd>)> {
        let mut stat = match fstatat_child(parent_fd, name) {
            Ok(s) => s,
            Err(_) => {
                self.add_bounded_error(InventoryErrorCode::InternalError);
                return None;
            }
        };
        if stat_is_symlink(&stat) {
            return Some((stat, None));
        }
        let mut child_dir_fd = None;
        if stat_is_dir(&stat) {
            let Ok(fd) = open_child_dir_at(parent_fd, name) else {
                self.add_bounded_error(InventoryErrorCode::InternalError);
                return None;
            };
            let Ok(opened_stat) = fstat_fd(fd.raw()) else {
                self.add_bounded_error(InventoryErrorCode::InternalError);
                return None;
            };
            stat = opened_stat;
            child_dir_fd = Some(fd);
        }
        if !self.allowed_device_ids.contains(&stat_dev(&stat)) {
            self.add_bounded_error(InventoryErrorCode::InternalError);
            return None;
        }
        Some((stat, child_dir_fd))
    }

    fn push_row(
        &mut self,
        path: &Path,
        size_bytes: u64,
        stat: &libc::stat,
        row_error_start: usize,
    ) {
        self.total_bytes = self.total_bytes.saturating_add(size_bytes);
        let full_hash = compute_path_hash(path.as_os_str().as_bytes(), self.root_kind);
        let existing_refs: Vec<&str> = self.seen_short_hashes.iter().map(String::as_str).collect();
        let short_hash = compute_path_hash_short(&full_hash, &existing_refs);
        self.seen_short_hashes.push(short_hash.clone());

        let last_touched_at = stat_mtime(stat);
        let (mut lifecycle_classification, mut dry_run_recommendation) =
            classify_row(last_touched_at.as_deref(), self.root_kind);
        let partial_errors: Vec<String> = self.errors[row_error_start..]
            .iter()
            .take(SCAN_PARTIAL_ERRORS_MAX_PER_ROW)
            .map(|error| error.code.as_str().to_string())
            .collect();
        if !partial_errors.is_empty() {
            lifecycle_classification = LifecycleClassification::ScanError;
            dry_run_recommendation = DryRunRecommendation::NeedsOperatorReview;
        }

        self.rows.push(ScanRow {
            path_display: format!("<redacted:{short_hash}>"),
            path_hash: full_hash.clone(),
            path_hash_short: short_hash,
            correlation_key: full_hash,
            root_kind: self.root_kind,
            lifecycle_classification,
            dry_run_recommendation: Some(dry_run_recommendation),
            estimated_size_bytes: size_bytes.to_string(),
            last_touched_at,
            status_token: if partial_errors.is_empty() {
                InventoryStatus::Complete
            } else {
                InventoryStatus::Partial
            }
            .as_str()
            .to_string(),
            generated_at: self.now_ts.clone(),
            partial_errors,
        });
    }
}

fn error_scan_result(
    code: InventoryErrorCode,
    root_kind: RootKind,
    status: InventoryStatus,
    generated_at: String,
) -> ScanResult {
    ScanResult {
        status,
        generated_at,
        rows: Vec::new(),
        errors: vec![ScanError {
            code,
            message: "<redacted>".to_string(),
            root_kind: Some(root_kind),
            phase: None,
        }],
        summary_estimated_bytes: 0,
        truncated: false,
        error_count_observed: 1,
    }
}

// ── Scan execution ────────────────────────────────────────────────────────────

/// Synchronous (blocking) scan of a diagnostic test root.
pub fn scan_diagnostic_test_root(
    target: &ScanRootTarget,
    limit: usize,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> ScanResult {
    #[cfg(test)]
    let _guard = scan_execution_test_lock();
    scan_diagnostic_test_root_impl(target, limit, deadline, cancelled)
}

fn scan_diagnostic_test_root_impl(
    target: &ScanRootTarget,
    limit: usize,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> ScanResult {
    let generated_at = Utc::now().to_rfc3339();
    let Ok(root_meta) = std::fs::symlink_metadata(&target.path) else {
        return error_scan_result(
            InventoryErrorCode::RootUnreadable,
            target.root_kind,
            InventoryStatus::Error,
            generated_at,
        );
    };
    if root_meta.file_type().is_symlink() {
        return error_scan_result(
            InventoryErrorCode::InvalidRootOverride,
            target.root_kind,
            InventoryStatus::Error,
            generated_at,
        );
    }
    let root_fd = match open_absolute_dir_nofollow(&target.path) {
        Ok(fd) => fd,
        Err(err) => {
            let symlink_escape = err.raw_os_error() == Some(libc::ELOOP);
            return error_scan_result(
                if symlink_escape {
                    InventoryErrorCode::InvalidRootOverride
                } else {
                    InventoryErrorCode::RootUnreadable
                },
                target.root_kind,
                if symlink_escape {
                    InventoryStatus::Error
                } else {
                    InventoryStatus::Partial
                },
                generated_at,
            );
        }
    };
    let Ok(root_stat) = fstat_fd(root_fd.raw()) else {
        return error_scan_result(
            InventoryErrorCode::RootUnreadable,
            target.root_kind,
            InventoryStatus::Partial,
            generated_at,
        );
    };

    if limit == 0 {
        return ScanResult {
            status: InventoryStatus::Complete,
            generated_at,
            rows: Vec::new(),
            errors: Vec::new(),
            summary_estimated_bytes: 0,
            truncated: false,
            error_count_observed: 0,
        };
    }

    let Ok(mut root_stream) = DirStream::from_fd(root_fd) else {
        return error_scan_result(
            InventoryErrorCode::RootUnreadable,
            target.root_kind,
            InventoryStatus::Partial,
            generated_at,
        );
    };

    let root_dev = stat_dev(&root_stat);
    let mut acc = ScanAccumulator {
        root_kind: target.root_kind,
        allowed_device_ids: admitted_device_ids(target.root_kind, root_dev),
        deadline,
        cancelled,
        now_ts: Utc::now().to_rfc3339(),
        rows: Vec::new(),
        errors: Vec::new(),
        status: InventoryStatus::Complete,
        total_bytes: 0,
        entry_count: 0,
        last_check: Instant::now(),
        seen_short_hashes: Vec::new(),
        visited_dirs: HashSet::from([(root_dev, stat_ino(&root_stat))]),
        reported_duplicate_dirs: HashSet::new(),
        error_count_observed: 0,
    };

    while acc.rows.len() < limit {
        if acc.check_terminal("enumeration") {
            break;
        }
        let Some(name) = root_stream.next_name() else {
            break;
        };
        match acc.tick_entry() {
            Ok(true) => {
                acc.check_terminal("enumeration");
                break;
            }
            Ok(false) => {}
            Err(()) => break,
        }

        let path = target.path.join(OsStr::from_bytes(&name));
        let Some((stat, child_dir_fd)) = acc.open_checked_child(root_stream.fd(), &name) else {
            continue;
        };

        if stat_is_symlink(&stat) {
            let target_is_dir = fstatat_child_follow(root_stream.fd(), &name)
                .map(|target_stat| stat_is_dir(&target_stat))
                .unwrap_or(false);
            if target_is_dir {
                acc.add_bounded_error(InventoryErrorCode::InternalError);
            } else {
                let row_error_start = acc.errors.len();
                acc.push_row(&path, stat_size(&stat), &stat, row_error_start);
            }
            continue;
        }

        if let Some(fd) = child_dir_fd {
            let id = (stat_dev(&stat), stat_ino(&stat));
            if acc.visited_dirs.len() >= SCAN_MAX_VISITED_DIRS {
                acc.add_bounded_error(InventoryErrorCode::InternalError);
                continue;
            }
            if !acc.visited_dirs.insert(id) {
                if acc.reported_duplicate_dirs.insert(id) {
                    acc.add_bounded_error(InventoryErrorCode::InternalError);
                }
                continue;
            }
            let row_error_start = acc.errors.len();
            let size_bytes = estimate_dir_size(fd, path.clone(), &mut acc);
            if acc.check_terminal("size_estimation") {
                break;
            }
            acc.push_row(&path, size_bytes, &stat, row_error_start);
        } else {
            let row_error_start = acc.errors.len();
            acc.push_row(&path, stat_size(&stat), &stat, row_error_start);
        }
    }

    let truncated = acc.status == InventoryStatus::Complete && acc.rows.len() >= limit;
    ScanResult {
        status: acc.status,
        generated_at,
        rows: acc.rows,
        errors: acc.errors,
        summary_estimated_bytes: acc.total_bytes,
        truncated,
        error_count_observed: acc.error_count_observed,
    }
}

// ── Advisory lifecycle classification (read-only, dry-run only) ──────────────

const AGE_ACTIVE_SECS: i64 = 60 * 60; // 1 hour
const AGE_RECENT_SECS: i64 = 24 * 60 * 60; // 24 hours
const AGE_TERMINAL_SECS: i64 = 7 * 24 * 60 * 60; // 7 days

fn classify_row(
    last_touched_at: Option<&str>,
    root_kind: RootKind,
) -> (LifecycleClassification, DryRunRecommendation) {
    if root_kind == RootKind::LegacyChainworksTmp {
        return (
            LifecycleClassification::LegacyUnmanaged,
            DryRunRecommendation::WouldMigrateLegacyManifestAfterFutureMigrationEnabled,
        );
    }
    let age_secs = last_touched_at
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_seconds());
    match age_secs {
        None => (
            LifecycleClassification::Unknown,
            DryRunRecommendation::NeedsOperatorReview,
        ),
        Some(secs) if secs < AGE_ACTIVE_SECS => (
            LifecycleClassification::ActiveOrRecent,
            DryRunRecommendation::WouldKeepActive,
        ),
        Some(secs) if secs < AGE_RECENT_SECS => (
            LifecycleClassification::ActiveOrRecent,
            DryRunRecommendation::WouldKeepRecent,
        ),
        Some(secs) if secs < AGE_TERMINAL_SECS => (
            LifecycleClassification::TerminalCandidate,
            DryRunRecommendation::NeedsOperatorReview,
        ),
        Some(_) => (
            LifecycleClassification::OrphanCandidate,
            DryRunRecommendation::WouldDeleteAfterFutureApproval,
        ),
    }
}

/// Iterative directory size estimation holding at most one open `DirStream`
/// per active depth level (`O(depth)` descriptors, SR-HIGH-001).
fn estimate_dir_size(root_fd: OwnedFd, root_path: PathBuf, acc: &mut ScanAccumulator<'_>) -> u64 {
    let mut total: u64 = 0;
    let Ok(root_stream) = DirStream::from_fd(root_fd) else {
        acc.add_bounded_error(InventoryErrorCode::InternalError);
        return total;
    };
    let mut stack: Vec<(DirStream, PathBuf)> = vec![(root_stream, root_path)];

    while let Some((mut stream, current_path)) = stack.pop() {
        if terminal_scan_status(acc.deadline, acc.cancelled).is_some() {
            return total;
        }
        let Some(name) = stream.next_name() else {
            continue;
        };
        match acc.tick_entry() {
            Ok(true) | Err(()) => return total,
            Ok(false) => {}
        }

        let Some((stat, child_dir_fd)) = acc.open_checked_child(stream.fd(), &name) else {
            stack.push((stream, current_path));
            continue;
        };
        if stat_is_symlink(&stat) {
            acc.add_bounded_error(InventoryErrorCode::InternalError);
            stack.push((stream, current_path));
            continue;
        }

        if let Some(fd) = child_dir_fd {
            let id = (stat_dev(&stat), stat_ino(&stat));
            let child_path = current_path.join(OsStr::from_bytes(&name));
            if stack.len() >= SCAN_MAX_DIR_DEPTH
                || child_path.as_os_str().len() > SCAN_MAX_PATH_BYTES
            {
                acc.add_bounded_error(InventoryErrorCode::SizeEstimationFailed);
                stack.push((stream, current_path));
            } else if acc.visited_dirs.len() >= SCAN_MAX_VISITED_DIRS {
                acc.add_bounded_error(InventoryErrorCode::InternalError);
                stack.push((stream, current_path));
            } else if acc.visited_dirs.insert(id) {
                match DirStream::from_fd(fd) {
                    Ok(child_stream) => {
                        stack.push((stream, current_path));
                        stack.push((child_stream, child_path));
                    }
                    Err(_) => {
                        acc.add_bounded_error(InventoryErrorCode::InternalError);
                        stack.push((stream, current_path));
                    }
                }
            } else {
                if acc.reported_duplicate_dirs.insert(id) {
                    acc.add_bounded_error(InventoryErrorCode::InternalError);
                }
                stack.push((stream, current_path));
            }
        } else {
            total = total.saturating_add(stat_size(&stat));
            stack.push((stream, current_path));
        }
    }
    total
}

fn add_terminal_error(
    errors: &mut Vec<ScanError>,
    status: InventoryStatus,
    phase: &'static str,
    root_kind: Option<RootKind>,
    observed_count: &mut usize,
) {
    let code = match status {
        InventoryStatus::Cancelled => InventoryErrorCode::Cancelled,
        InventoryStatus::Timeout => InventoryErrorCode::DeadlineExceeded,
        _ => return,
    };
    *observed_count += 1;
    if errors.len() < SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD {
        errors.push(ScanError {
            code,
            message: "<redacted>".to_string(),
            root_kind,
            phase: Some(phase),
        });
    }
}

fn artifact_kind_for_root(root_kind: RootKind) -> &'static str {
    match root_kind {
        RootKind::RunMetaRoot => "run_output",
        RootKind::ControlPlaneCache => "control_plane_cache",
        RootKind::ProviderHomeCopy => "provider_home_copy",
        RootKind::LegacyChainworksTmp => "legacy_unmanaged",
        RootKind::DiagnosticTestRoot => "diagnostic_fixture",
        RootKind::Unknown => "unknown",
    }
}

/// Assembles a `ScanResult` into the typed canonical `TempArtifactInventoryPayload`.
#[allow(clippy::too_many_arguments)]
pub fn assemble_scan_payload(
    result: ScanResult,
    include_dry_run: bool,
    limit: i32,
    timeout_ms: i32,
    queue_wait_ms: u64,
    scan_deadline_at: Option<String>,
    mode: InventoryMode,
) -> TempArtifactInventoryPayload {
    let now = Utc::now().to_rfc3339();
    let mut active_or_recent_count = 0usize;
    let mut terminal_candidate_count = 0usize;
    let mut orphan_candidate_count = 0usize;
    let mut legacy_unmanaged_count = 0usize;
    let mut dry_run_candidate_count = 0usize;
    let mut recommendation_counts = serde_json::Map::new();

    let rows: Vec<TempArtifactRow> = result
        .rows
        .into_iter()
        .map(|r| {
            match r.lifecycle_classification {
                LifecycleClassification::ActiveOrRecent => active_or_recent_count += 1,
                LifecycleClassification::TerminalCandidate => terminal_candidate_count += 1,
                LifecycleClassification::OrphanCandidate => orphan_candidate_count += 1,
                LifecycleClassification::LegacyUnmanaged => legacy_unmanaged_count += 1,
                LifecycleClassification::ScanError | LifecycleClassification::Unknown => {}
            }
            if include_dry_run {
                if let Some(rec) = r.dry_run_recommendation {
                    let count = recommendation_counts
                        .entry(rec.as_str())
                        .or_insert(serde_json::Value::from(0));
                    *count = serde_json::Value::from(count.as_i64().unwrap_or(0) + 1);
                    if !matches!(
                        rec,
                        DryRunRecommendation::WouldKeepActive
                            | DryRunRecommendation::WouldKeepRecent
                            | DryRunRecommendation::NoRecommendation
                            | DryRunRecommendation::Unknown
                    ) {
                        dry_run_candidate_count += 1;
                    }
                }
            }
            TempArtifactRow {
                path_display: r.path_display,
                path_hash: r.path_hash,
                path_hash_short: r.path_hash_short,
                correlation_key: r.correlation_key,
                root_kind: r.root_kind,
                artifact_kind: Some(artifact_kind_for_root(r.root_kind).to_string()),
                manifest_state: Some("unknown".to_string()),
                lifecycle_classification: r.lifecycle_classification,
                dry_run_recommendation: if include_dry_run {
                    r.dry_run_recommendation
                } else {
                    None
                },
                estimated_size_bytes: ByteCountString::new(r.estimated_size_bytes)
                    .unwrap_or_else(|_| ByteCountString::zero()),
                last_touched_at: r.last_touched_at,
                active_process_evidence: None,
                owner: None,
                owner_inference: None,
                status_token: r.status_token,
                generated_at: r.generated_at,
                partial_errors: r.partial_errors,
            }
        })
        .collect();

    let errors: Vec<TempArtifactError> = result
        .errors
        .into_iter()
        .map(|e| TempArtifactError {
            code: e.code,
            message: e.message,
            root_kind: e.root_kind,
            phase: e.phase.map(ToString::to_string),
        })
        .collect();

    let row_count = rows.len();
    let scan_error_count = result.error_count_observed.max(errors.len());

    TempArtifactInventoryPayload {
        schema_version: TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION.to_string(),
        status: result.status,
        enabled_state: EnabledState::Enabled,
        mode,
        disabled_reason_code: None,
        generated_at: result.generated_at.clone(),
        limits_applied: TempArtifactLimitsApplied {
            limit,
            timeout_ms,
            scan_deadline_at,
            queue_wait_ms,
        },
        summary: TempArtifactSummary {
            artifact_tree_count: row_count,
            estimated_bytes: ByteCountString::new(result.summary_estimated_bytes.to_string())
                .unwrap_or_else(|_| ByteCountString::zero()),
            active_or_recent_count,
            terminal_candidate_count,
            orphan_candidate_count,
            legacy_unmanaged_count,
            scan_error_count,
            dry_run_candidate_count,
            truncated: result.truncated,
            queue_wait_ms,
        },
        rows,
        errors,
        dry_run: include_dry_run.then(|| TempArtifactDryRun {
            schema_version: TEMP_ARTIFACT_DRY_RUN_SCHEMA_VERSION.to_string(),
            generated_at: Some(result.generated_at),
            recommendation_counts,
            mutation_guard: TempArtifactDryRunMutationGuard {
                status: MutationGuardStatus::Pass,
                checked_at: now.clone(),
            },
        }),
        mutation_guard: TempArtifactMutationGuard::new(MutationGuardStatus::Pass, now, true),
    }
}

/// Assembles the scan result into the canonical DTO JSON value.
#[allow(clippy::too_many_arguments)]
pub fn assemble_scan_dto(
    result: ScanResult,
    include_dry_run: bool,
    limit: i32,
    timeout_ms: i32,
    queue_wait_ms: u64,
    scan_deadline_at: Option<String>,
    mode: InventoryMode,
) -> serde_json::Value {
    serde_json::to_value(assemble_scan_payload(
        result,
        include_dry_run,
        limit,
        timeout_ms,
        queue_wait_ms,
        scan_deadline_at,
        mode,
    ))
    .expect("canonical payload must serialize")
}

// ── Multi-root scan ───────────────────────────────────────────────────────────

/// Scans multiple roots sequentially and aggregates results into a single ScanResult.
pub fn scan_multi_root(
    targets: &[ScanRootTarget],
    limit: usize,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> ScanResult {
    #[cfg(test)]
    let _guard = scan_execution_test_lock();
    scan_multi_root_impl(targets, limit, deadline, cancelled)
}

fn scan_multi_root_impl(
    targets: &[ScanRootTarget],
    limit: usize,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> ScanResult {
    let generated_at = Utc::now().to_rfc3339();
    let mut all_rows: Vec<ScanRow> = Vec::new();
    let mut all_errors: Vec<ScanError> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut worst_status = InventoryStatus::Complete;
    let mut total_error_count_observed: usize = 0;

    for target in targets {
        if let Some(terminal) = terminal_scan_status(deadline, cancelled) {
            worst_status = terminal;
            add_terminal_error(
                &mut all_errors,
                worst_status,
                "enumeration",
                None,
                &mut total_error_count_observed,
            );
            break;
        }
        let remaining_limit = limit.saturating_sub(all_rows.len());
        if remaining_limit == 0 {
            break;
        }

        let sub = scan_diagnostic_test_root_impl(target, remaining_limit, deadline, cancelled);
        total_bytes = total_bytes.saturating_add(sub.summary_estimated_bytes);
        total_error_count_observed += sub.error_count_observed;
        all_rows.extend(sub.rows);
        if all_errors.len() < SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD {
            let cap = SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD - all_errors.len();
            all_errors.extend(sub.errors.into_iter().take(cap));
        }

        worst_status = worse_status(worst_status, sub.status);
    }

    let truncated = all_rows.len() >= limit && worst_status == InventoryStatus::Complete;
    ScanResult {
        status: worst_status,
        generated_at,
        rows: all_rows,
        errors: all_errors,
        summary_estimated_bytes: total_bytes,
        truncated,
        error_count_observed: total_error_count_observed,
    }
}

fn worse_status(current: InventoryStatus, next: InventoryStatus) -> InventoryStatus {
    let rank = |s| match s {
        InventoryStatus::Error => 4,
        InventoryStatus::Timeout => 3,
        InventoryStatus::Cancelled => 2,
        InventoryStatus::Partial => 1,
        _ => 0,
    };
    if rank(next) > rank(current) {
        next
    } else {
        current
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, OnceLock};
    use tempfile::TempDir;

    static SHUTDOWN_FLAG_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();
    fn shutdown_flag_lock() -> std::sync::MutexGuard<'static, ()> {
        SHUTDOWN_FLAG_MUTEX
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn far_deadline() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    fn past_deadline() -> Instant {
        Instant::now() - Duration::from_millis(1)
    }

    fn not_cancelled() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn make_target(path: PathBuf) -> ScanRootTarget {
        ScanRootTarget {
            path: std::fs::canonicalize(&path).unwrap_or(path),
            root_kind: RootKind::DiagnosticTestRoot,
        }
    }

    fn temp_with_files(files: &[(&str, &[u8])]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        dir
    }

    fn scan_dir(path: &Path, limit: usize) -> ScanResult {
        scan_diagnostic_test_root(
            &make_target(path.to_path_buf()),
            limit,
            far_deadline(),
            &not_cancelled(),
        )
    }

    fn make_fifo(path: &Path) {
        let cstr = CString::new(path.as_os_str().as_bytes()).expect("no NUL in temp path");
        assert_eq!(unsafe { libc::mkfifo(cstr.as_ptr(), 0o600) }, 0);
    }

    fn load_status_by_field_matrix_fixture() -> serde_json::Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/evidence/089/temp-inventory/contracts/status-by-field-matrix.fixture.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        serde_json::from_str(&raw).expect("fixture must be valid JSON")
    }

    fn assert_mapping_entry_matches(
        fixture: &serde_json::Value,
        condition: &str,
        classification: LifecycleClassification,
        recommendation: DryRunRecommendation,
    ) {
        let entry = fixture["classification_dry_run_mapping"]
            .as_array()
            .expect("classification_dry_run_mapping must be an array")
            .iter()
            .find(|entry| entry["condition"] == condition)
            .unwrap_or_else(|| panic!("fixture missing mapping entry {condition:?}"));
        assert_eq!(entry["lifecycle_classification"], classification.as_str());
        assert_eq!(entry["dry_run_recommendation"], recommendation.as_str());
    }

    // ── classify_row ──────────────────────────────────────────────────────────

    #[test]
    fn p089_classify_row_legacy_root_is_always_legacy_unmanaged() {
        assert_eq!(
            classify_row(None, RootKind::LegacyChainworksTmp),
            (
                LifecycleClassification::LegacyUnmanaged,
                DryRunRecommendation::WouldMigrateLegacyManifestAfterFutureMigrationEnabled
            )
        );
    }

    #[test]
    fn p089_classify_row_missing_timestamp_is_unknown() {
        assert_eq!(
            classify_row(None, RootKind::RunMetaRoot),
            (
                LifecycleClassification::Unknown,
                DryRunRecommendation::NeedsOperatorReview
            )
        );
    }

    #[test]
    fn p089_classify_row_recent_timestamp_is_active_or_recent_keep_active() {
        let ts = Utc::now().to_rfc3339();
        assert_eq!(
            classify_row(Some(&ts), RootKind::RunMetaRoot),
            (
                LifecycleClassification::ActiveOrRecent,
                DryRunRecommendation::WouldKeepActive
            )
        );
    }

    #[test]
    fn p089_classify_row_hours_old_is_active_or_recent_keep_recent() {
        let ts = (Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        assert_eq!(
            classify_row(Some(&ts), RootKind::RunMetaRoot),
            (
                LifecycleClassification::ActiveOrRecent,
                DryRunRecommendation::WouldKeepRecent
            )
        );
    }

    #[test]
    fn p089_classify_row_days_old_is_terminal_candidate() {
        let ts = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        assert_eq!(
            classify_row(Some(&ts), RootKind::RunMetaRoot),
            (
                LifecycleClassification::TerminalCandidate,
                DryRunRecommendation::NeedsOperatorReview
            )
        );
    }

    #[test]
    fn p089_classify_row_weeks_old_is_orphan_candidate() {
        let ts = (Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        assert_eq!(
            classify_row(Some(&ts), RootKind::RunMetaRoot),
            (
                LifecycleClassification::OrphanCandidate,
                DryRunRecommendation::WouldDeleteAfterFutureApproval
            )
        );
    }

    #[test]
    fn p089_status_by_field_matrix_fixture_age_thresholds_match_scanner_constants() {
        let fixture = load_status_by_field_matrix_fixture();
        let thresholds = &fixture["age_thresholds_seconds"];
        assert_eq!(thresholds["AGE_ACTIVE_SECS"], AGE_ACTIVE_SECS);
        assert_eq!(thresholds["AGE_RECENT_SECS"], AGE_RECENT_SECS);
        assert_eq!(thresholds["AGE_TERMINAL_SECS"], AGE_TERMINAL_SECS);
    }

    #[test]
    fn p089_status_by_field_matrix_fixture_classification_mapping_matches_classify_row() {
        let fixture = load_status_by_field_matrix_fixture();
        let now_ts = Utc::now().to_rfc3339();
        let hours_ts = (Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        let days_ts = (Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        let weeks_ts = (Utc::now() - chrono::Duration::days(30)).to_rfc3339();

        for (condition, ts, rk) in [
            (
                "root_kind = legacy_chainworks_tmp (any age)",
                None,
                RootKind::LegacyChainworksTmp,
            ),
            (
                "last-touched timestamp missing or unparsable",
                None,
                RootKind::RunMetaRoot,
            ),
            (
                "touched under 1 hour ago",
                Some(now_ts.as_str()),
                RootKind::RunMetaRoot,
            ),
            (
                "touched under 24 hours ago",
                Some(hours_ts.as_str()),
                RootKind::RunMetaRoot,
            ),
            (
                "touched under 7 days ago",
                Some(days_ts.as_str()),
                RootKind::RunMetaRoot,
            ),
            (
                "touched 7 days ago or older",
                Some(weeks_ts.as_str()),
                RootKind::RunMetaRoot,
            ),
        ] {
            let (cls, rec) = classify_row(ts, rk);
            assert_mapping_entry_matches(&fixture, condition, cls, rec);
        }
        assert_mapping_entry_matches(
            &fixture,
            "row accumulated any row-level partial error (overrides the age-derived pair above)",
            LifecycleClassification::ScanError,
            DryRunRecommendation::NeedsOperatorReview,
        );
    }

    #[test]
    fn p089_hidden_readback_row_carries_real_classification_not_unknown() {
        let dir = temp_with_files(&[("fresh.txt", b"data")]);
        let result = scan_dir(dir.path(), 10);
        assert_eq!(result.rows.len(), 1);
        let row = &result.rows[0];
        assert_ne!(
            row.lifecycle_classification,
            LifecycleClassification::Unknown
        );
        assert_eq!(row.status_token, "complete");
        assert!(row.dry_run_recommendation.is_some());
        assert_ne!(
            row.dry_run_recommendation,
            Some(DryRunRecommendation::NoRecommendation)
        );
    }

    #[test]
    fn p089_assemble_scan_dto_summary_counts_reflect_row_classifications() {
        let dir = temp_with_files(&[("fresh.txt", b"data")]);
        let result = scan_dir(dir.path(), 10);
        let dto = assemble_scan_dto(
            result,
            true,
            500,
            5000,
            0,
            None,
            InventoryMode::HiddenReadback,
        );
        assert_eq!(dto["summary"]["active_or_recent_count"], 1);
        assert_eq!(dto["summary"]["dry_run_candidate_count"], 0);
        let row = &dto["rows"][0];
        assert_eq!(row["artifact_kind"], "diagnostic_fixture");
        assert_eq!(row["manifest_state"], "unknown");
        assert!(row["active_process_evidence"].is_null());
        assert!(row["owner"].is_null());
        assert!(row["owner_inference"].is_null());
        assert_eq!(
            dto["dry_run"]["recommendation_counts"]["would_keep_active"],
            1
        );
    }

    #[test]
    fn p089_nested_entry_error_is_bounded_on_its_row() {
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::os::unix::fs::symlink(outside.path(), tree.join("escape")).unwrap();

        let result = scan_dir(dir.path(), 10);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(
            result.rows[0].lifecycle_classification,
            LifecycleClassification::ScanError
        );
        assert_eq!(result.rows[0].status_token, "partial");
        assert_eq!(result.rows[0].partial_errors, vec!["internal_error"]);
        assert!(result.rows[0].partial_errors.len() <= SCAN_PARTIAL_ERRORS_MAX_PER_ROW);
    }

    // ── Permit guard tests ────────────────────────────────────────────────────

    #[test]
    fn p089_scan_permit_guard_acquires_successfully() {
        assert!(ScanPermitGuard::try_acquire("test-context-acquire").is_ok());
    }

    #[test]
    fn p089_scan_permit_guard_releases_on_drop() {
        let key = "test-context-release";
        drop(ScanPermitGuard::try_acquire(key).expect("first acquire"));
        assert!(ScanPermitGuard::try_acquire(key).is_ok());
    }

    #[test]
    fn p089_scan_permit_guard_resource_exhausted_when_context_full() {
        let key = "test-context-exhausted";
        let _guard = ScanPermitGuard::try_acquire(key).expect("first acquire");
        assert_eq!(
            ScanPermitGuard::try_acquire(key).err(),
            Some(ScanPermitError::ResourceExhausted)
        );
    }

    #[test]
    fn p089_scan_permit_guard_concurrent_first_acquire_never_exceeds_context_max() {
        use std::sync::atomic::AtomicUsize;
        let key = "test-context-concurrent-race";
        let attempts = 32;
        let barrier = Arc::new(std::sync::Barrier::new(attempts));
        let concurrent = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..attempts)
            .map(|_| {
                let (b, c, p) = (
                    Arc::clone(&barrier),
                    Arc::clone(&concurrent),
                    Arc::clone(&peak),
                );
                std::thread::spawn(move || {
                    b.wait();
                    if let Ok(_guard) = ScanPermitGuard::try_acquire(key) {
                        let now = c.fetch_add(1, Ordering::SeqCst) + 1;
                        p.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        c.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= SCAN_CONTEXT_PERMIT_MAX);
    }

    #[tokio::test]
    async fn p089_permit_lease_survives_request_timeout_until_worker_actually_exits() {
        let key = "test-context-permit-lease-survives-timeout";
        let permit = ScanPermitGuard::try_acquire(key).expect("first acquire");
        let mut handle = tokio::task::spawn_blocking(move || {
            std::thread::sleep(Duration::from_millis(200));
            permit
        });
        let timed_out = tokio::select! {
            _ = &mut handle => false,
            _ = tokio::time::sleep(Duration::from_millis(20)) => true,
        };
        assert!(timed_out);
        assert_eq!(
            ScanPermitGuard::try_acquire(key).err(),
            Some(ScanPermitError::ResourceExhausted)
        );
        handle.await.unwrap();
        assert!(ScanPermitGuard::try_acquire(key).is_ok());
    }

    // ── Scanner traversal tests ───────────────────────────────────────────────

    #[test]
    fn p089_scan_empty_root_returns_zero_rows() {
        let dir = TempDir::new().unwrap();
        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 0);
        assert_eq!(result.status, InventoryStatus::Complete);
        assert!(!result.truncated);
    }

    #[test]
    fn p089_scan_returns_rows_for_immediate_children() {
        let dir = temp_with_files(&[("file1.txt", b"hello"), ("file2.txt", b"world")]);
        std::fs::create_dir(dir.path().join("subdir")).unwrap();
        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 3);
        assert_eq!(result.status, InventoryStatus::Complete);
    }

    #[test]
    fn p089_scan_path_display_is_redacted_not_raw() {
        let dir = temp_with_files(&[("secret.txt", b"secret content")]);
        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 1);
        let display = &result.rows[0].path_display;
        assert!(!display.contains(dir.path().to_string_lossy().as_ref()));
        assert!(display.starts_with("<redacted:"));
    }

    #[test]
    fn p089_scan_path_hash_is_64_hex_chars() {
        let dir = temp_with_files(&[("f.txt", b"x")]);
        let result = scan_dir(dir.path(), 500);
        let row = &result.rows[0];
        assert_eq!(row.path_hash.len(), 64);
        assert!(row
            .path_hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert!((12..=20).contains(&row.path_hash_short.len()));
    }

    #[test]
    fn p089_scan_symlinked_dir_not_descended() {
        let dir = TempDir::new().unwrap();
        let target_dir = temp_with_files(&[("secret.txt", b"in linked dir")]);
        std::os::unix::fs::symlink(target_dir.path(), dir.path().join("link_to_dir")).unwrap();

        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 0);
        assert!(!result.errors.is_empty());
    }

    #[test]
    fn p089_scan_symlinked_file_produces_link_metadata_row() {
        let dir = TempDir::new().unwrap();
        let target_dir = temp_with_files(&[(
            "real_target.txt",
            b"target file content that must never be read",
        )]);
        let target_file = target_dir.path().join("real_target.txt");
        std::os::unix::fs::symlink(&target_file, dir.path().join("link_to_file")).unwrap();

        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 1);
        let row = &result.rows[0];
        assert_eq!(row.status_token, "complete");
        assert!(row.partial_errors.is_empty());
        assert!(row.path_display.starts_with("<redacted:"));
        let target_real_size = std::fs::metadata(&target_file).unwrap().len();
        assert_ne!(
            row.estimated_size_bytes.parse::<u64>().unwrap(),
            target_real_size
        );
    }

    #[test]
    fn p089_scan_dangling_symlink_produces_link_metadata_row() {
        let dir = TempDir::new().unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("does-not-exist"),
            dir.path().join("dangling_link"),
        )
        .unwrap();
        let result = scan_dir(dir.path(), 500);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].status_token, "complete");
    }

    #[test]
    fn p089_scan_respects_row_limit() {
        let dir = TempDir::new().unwrap();
        for i in 0..10 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), b"x").unwrap();
        }
        assert!(scan_dir(dir.path(), 5).rows.len() <= 5);
    }

    #[test]
    fn p089_scan_cancellation_respected() {
        let dir = temp_with_files(&[("f0.txt", b"x"), ("f1.txt", b"x")]);
        let cancelled = Arc::new(AtomicBool::new(true));
        let result = scan_diagnostic_test_root(
            &make_target(dir.path().to_path_buf()),
            500,
            far_deadline(),
            &cancelled,
        );
        assert_eq!(result.status, InventoryStatus::Cancelled);
        assert!(result.errors.iter().any(|e| {
            e.code == InventoryErrorCode::Cancelled && e.phase == Some("enumeration")
        }));
    }

    #[test]
    fn p089_scan_past_deadline_returns_timeout() {
        let dir = temp_with_files(&[("f0.txt", b"x"), ("f1.txt", b"x")]);
        let result = scan_diagnostic_test_root(
            &make_target(dir.path().to_path_buf()),
            500,
            past_deadline(),
            &not_cancelled(),
        );
        assert_eq!(result.status, InventoryStatus::Timeout);
        assert!(result.errors.iter().any(|e| {
            e.code == InventoryErrorCode::DeadlineExceeded && e.phase == Some("enumeration")
        }));
    }

    #[test]
    fn p089_scan_estimated_bytes_is_decimal_string() {
        let dir = temp_with_files(&[("f.txt", b"hello world")]);
        let result = scan_dir(dir.path(), 500);
        assert!(ByteCountString::new(&result.rows[0].estimated_size_bytes).is_ok());
    }

    #[test]
    fn p089_scan_mutation_guard_no_mutations_in_result() {
        let dir = temp_with_files(&[("f.txt", b"data")]);
        let dto = assemble_scan_dto(
            scan_dir(dir.path(), 500),
            true,
            500,
            5000,
            0,
            None,
            InventoryMode::HiddenReadback,
        );
        let guard = &dto["mutation_guard"];
        for flag in [
            "no_delete",
            "no_prune",
            "no_chmod",
            "no_persist",
            "no_retry",
        ] {
            assert_eq!(guard[flag], true, "mutation_guard.{flag} must be true");
        }
    }

    #[test]
    fn p089_scan_assemble_dto_disabled_dry_run_null() {
        let dir = TempDir::new().unwrap();
        let dto = assemble_scan_dto(
            scan_dir(dir.path(), 500),
            false,
            500,
            5000,
            0,
            None,
            InventoryMode::HiddenReadback,
        );
        assert!(dto["dry_run"].is_null());
    }

    #[test]
    fn p089_scan_assemble_dto_schema_version() {
        let dir = TempDir::new().unwrap();
        let dto = assemble_scan_dto(
            scan_dir(dir.path(), 500),
            true,
            500,
            5000,
            0,
            None,
            InventoryMode::HiddenReadback,
        );
        assert_eq!(
            dto["schema_version"],
            TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION
        );
    }

    #[test]
    fn p089_scan_nonexistent_root_returns_error_status() {
        let target = ScanRootTarget {
            path: PathBuf::from("/tmp/p089_nonexistent_test_root_xyz_abc"),
            root_kind: RootKind::DiagnosticTestRoot,
        };
        let result = scan_diagnostic_test_root(&target, 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Error);
        assert_eq!(result.errors[0].code, InventoryErrorCode::RootUnreadable);
    }

    #[test]
    fn p089_scan_estimated_bytes_accounted() {
        let dir = temp_with_files(&[("a.txt", b"1234567890")]);
        assert!(scan_dir(dir.path(), 500).summary_estimated_bytes > 0);
    }

    #[test]
    fn p089_scan_symlinked_root_returns_error() {
        let real_dir = temp_with_files(&[("secret.txt", b"content")]);
        let container = TempDir::new().unwrap();
        let link_path = container.path().join("symlink_root");
        std::os::unix::fs::symlink(real_dir.path(), &link_path).unwrap();

        let target = ScanRootTarget {
            path: link_path,
            root_kind: RootKind::DiagnosticTestRoot,
        };
        let result = scan_diagnostic_test_root(&target, 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Error);
        assert_eq!(
            result.errors[0].code,
            InventoryErrorCode::InvalidRootOverride
        );
        assert!(result.rows.is_empty());
    }

    #[test]
    fn p089_scan_correlation_key_equals_path_hash() {
        let dir = temp_with_files(&[("f.txt", b"x")]);
        let result = scan_dir(dir.path(), 500);
        let row = &result.rows[0];
        assert_eq!(row.correlation_key, row.path_hash);
        assert_eq!(row.path_hash.len(), 64);
    }

    // ── scan_multi_root tests ─────────────────────────────────────────────────

    #[test]
    fn p089_scan_multi_root_empty_targets_returns_complete() {
        let result = scan_multi_root(&[], 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Complete);
        assert_eq!(result.rows.len(), 0);
        assert_eq!(result.summary_estimated_bytes, 0);
        assert!(!result.truncated);
    }

    #[test]
    fn p089_scan_multi_root_aggregates_rows_from_two_roots() {
        let _guard = shutdown_flag_lock();
        let dir1 = temp_with_files(&[("a.txt", b"aaa")]);
        let dir2 = temp_with_files(&[("b.txt", b"bbb")]);
        let targets = [
            make_target(dir1.path().to_path_buf()),
            make_target(dir2.path().to_path_buf()),
        ];
        let result = scan_multi_root(&targets, 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Complete);
        assert_eq!(result.rows.len(), 2);
        assert!(result.summary_estimated_bytes > 0);
    }

    #[test]
    fn p089_scan_multi_root_respects_limit_across_roots() {
        let dir1 = TempDir::new().unwrap();
        let dir2 = TempDir::new().unwrap();
        for i in 0..5 {
            std::fs::write(dir1.path().join(format!("f{i}.txt")), b"x").unwrap();
            std::fs::write(dir2.path().join(format!("g{i}.txt")), b"x").unwrap();
        }
        let targets = [
            make_target(dir1.path().to_path_buf()),
            make_target(dir2.path().to_path_buf()),
        ];
        assert!(
            scan_multi_root(&targets, 6, far_deadline(), &not_cancelled())
                .rows
                .len()
                <= 6
        );
    }

    #[test]
    fn p089_scan_multi_root_nonexistent_root_produces_partial_or_error() {
        let _guard = shutdown_flag_lock();
        let dir = temp_with_files(&[("good.txt", b"x")]);
        let targets = [
            make_target(dir.path().to_path_buf()),
            ScanRootTarget {
                path: PathBuf::from("/tmp/p089_multi_root_nonexistent_xyz"),
                root_kind: RootKind::DiagnosticTestRoot,
            },
        ];
        let result = scan_multi_root(&targets, 500, far_deadline(), &not_cancelled());
        assert!(!result.errors.is_empty());
        assert!(matches!(
            result.status,
            InventoryStatus::Partial | InventoryStatus::Error
        ));
    }

    #[test]
    fn p089_context_semaphore_map_evicts_idle_entries() {
        let base_key = "p089-eviction-regression-";
        for i in 0..10 {
            drop(ScanPermitGuard::try_acquire(&format!("{base_key}{i}")).expect("acquire"));
        }
        let _trigger_guard = ScanPermitGuard::try_acquire(&format!("{base_key}trigger"));
        let pool = CONTEXT_SEMAPHORES.get_or_init(|| Mutex::new(HashMap::new()));
        let map = pool.lock().unwrap_or_else(|e| e.into_inner());
        let live: Vec<_> = map.keys().filter(|k| k.starts_with(base_key)).collect();
        assert!(live.len() <= 1, "idle entries must be evicted: {live:?}");
    }

    #[test]
    fn p089_scan_global_shutdown_signal_stops_scan() {
        let _guard = shutdown_flag_lock();
        let _scan_guard = scan_execution_test_lock();
        GLOBAL_SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);

        let dir = TempDir::new().unwrap();
        for i in 0..20 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), b"x").unwrap();
        }
        GLOBAL_SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        let result = scan_diagnostic_test_root_impl(
            &make_target(dir.path().to_path_buf()),
            500,
            far_deadline(),
            &not_cancelled(),
        );
        GLOBAL_SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
        assert_eq!(result.status, InventoryStatus::Cancelled);
    }

    #[test]
    fn p089_request_global_shutdown_is_callable() {
        let _guard = shutdown_flag_lock();
        let _scan_guard = scan_execution_test_lock();
        request_global_shutdown();
        GLOBAL_SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    }

    // ── SEC-P089-HIGH-001 regressions ─────────────────────────────────────────

    #[test]
    fn p089_scan_root_symlink_swap_rejected() {
        let real_dir = temp_with_files(&[("escaped.txt", b"escaped content")]);
        let container = TempDir::new().unwrap();
        let scan_target = container.path().join("scan_target");
        std::fs::create_dir(&scan_target).unwrap();
        std::fs::write(scan_target.join("benign.txt"), b"ok").unwrap();

        let baseline = scan_dir(&scan_target, 500);
        assert_eq!(baseline.status, InventoryStatus::Complete);
        assert_eq!(baseline.rows.len(), 1);

        std::fs::remove_dir_all(&scan_target).unwrap();
        std::os::unix::fs::symlink(real_dir.path(), &scan_target).unwrap();

        let target = ScanRootTarget {
            path: scan_target,
            root_kind: RootKind::DiagnosticTestRoot,
        };
        let result = scan_diagnostic_test_root(&target, 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Error);
        assert_eq!(
            result.errors[0].code,
            InventoryErrorCode::InvalidRootOverride
        );
        assert!(result.rows.is_empty());
    }

    #[test]
    fn p089_scan_nested_dir_symlink_swap_rejected() {
        let real_dir = temp_with_files(&[("escaped.txt", b"escaped content")]);
        let container = TempDir::new().unwrap();
        let subdir = container.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::write(subdir.join("child.txt"), b"child").unwrap();

        let baseline = scan_dir(container.path(), 500);
        assert_eq!(baseline.status, InventoryStatus::Complete);
        let row_bytes: u64 = baseline
            .rows
            .iter()
            .map(|r| r.estimated_size_bytes.parse::<u64>().unwrap_or(0))
            .sum();
        assert!(row_bytes > 0);

        std::fs::remove_dir_all(&subdir).unwrap();
        std::os::unix::fs::symlink(real_dir.path(), &subdir).unwrap();

        let result = scan_dir(container.path(), 500);
        assert!(!result.errors.is_empty());
        assert!(result
            .rows
            .iter()
            .all(|r| !r.path_display.contains("escaped")));
    }

    #[test]
    fn p089_scan_deeply_nested_chain_is_depth_bounded_not_descriptor_unbounded() {
        let container = TempDir::new().unwrap();
        let mut current = container.path().to_path_buf();
        for i in 0..(SCAN_MAX_DIR_DEPTH + 32) {
            current = current.join(format!("d{i}"));
            std::fs::create_dir(&current).unwrap();
        }
        std::fs::write(current.join("leaf.txt"), b"leaf content").unwrap();

        let result = scan_dir(container.path(), 500);
        assert!(result.error_count_observed > 0);
        assert!(matches!(
            result.status,
            InventoryStatus::Complete | InventoryStatus::Partial
        ));
    }

    #[test]
    fn p089_scan_root_intermediate_symlink_component_rejected() {
        let outside = TempDir::new().unwrap();
        let escaped_leaf = outside.path().join("leaf");
        std::fs::create_dir(&escaped_leaf).unwrap();
        std::fs::write(escaped_leaf.join("escaped.txt"), b"escaped").unwrap();

        let container = TempDir::new().unwrap();
        let link = container.path().join("link_to_outside");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        let target = ScanRootTarget {
            path: link.join("leaf"),
            root_kind: RootKind::DiagnosticTestRoot,
        };
        let result = scan_diagnostic_test_root(&target, 500, far_deadline(), &not_cancelled());
        assert_eq!(result.status, InventoryStatus::Error);
        assert!(result.rows.is_empty());
    }

    #[test]
    fn p089_open_child_dir_at_rejects_fifo_immediately() {
        let container = TempDir::new().unwrap();
        make_fifo(&container.path().join("not_a_dir"));
        let parent_cstr = CString::new(container.path().as_os_str().as_bytes()).unwrap();
        let parent_fd = unsafe {
            libc::open(
                parent_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
            )
        };
        assert!(parent_fd >= 0);
        let parent_owned = OwnedFd::new(parent_fd);
        let err = open_child_dir_at(parent_owned.raw(), b"not_a_dir")
            .err()
            .expect("FIFO must be rejected");
        let raw = err.raw_os_error().unwrap_or(0);
        assert!(
            raw == libc::ENOTDIR
                || raw == libc::ENXIO
                || matches!(
                    err.kind(),
                    io::ErrorKind::Other | io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
                )
        );
    }

    #[test]
    fn p089_scan_child_fifo_produces_bounded_error_not_hang() {
        let container = temp_with_files(&[("regular.txt", b"ok")]);
        make_fifo(&container.path().join("trap_fifo"));
        let result = scan_dir(container.path(), 500);
        assert!(matches!(
            result.status,
            InventoryStatus::Complete | InventoryStatus::Partial
        ));
    }
}
