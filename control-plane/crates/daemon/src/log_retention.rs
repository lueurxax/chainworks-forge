//! Log retention (Proposal 042 §9.1): enforces 50 MiB total, 7-day age, and 5-file count caps
//! across rotated `daemon.log.*` files while exempting the live log file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const MAX_ROTATED_FILES: usize = 5;

#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct RetentionReport {
    pub rotated_found: usize,
    pub deleted_by_age: usize,
    pub deleted_by_count: usize,
    pub deleted_by_size: usize,
    pub bytes_freed: u64,
}

pub fn enforce_retention(log_dir: &Path, live_basename: &str) -> RetentionReport {
    enforce_retention_with(
        log_dir,
        live_basename,
        MAX_TOTAL_BYTES,
        MAX_AGE,
        MAX_ROTATED_FILES,
        SystemTime::now(),
    )
}

pub fn enforce_retention_with(
    log_dir: &Path,
    live_basename: &str,
    max_total_bytes: u64,
    max_age: Duration,
    max_rotated_files: usize,
    now: SystemTime,
) -> RetentionReport {
    let mut report = RetentionReport::default();
    let Ok(entries) = fs::read_dir(log_dir) else {
        return report;
    };

    struct Candidate {
        path: PathBuf,
        modified: SystemTime,
        size: u64,
    }
    let rotated_prefix = format!("{live_basename}.");
    let mut candidates: Vec<Candidate> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if name == live_basename || !name.starts_with(&rotated_prefix) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            meta.is_file().then(|| Candidate {
                path,
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                size: meta.len(),
            })
        })
        .collect();

    report.rotated_found = candidates.len();
    candidates.sort_by(|a, b| b.modified.cmp(&a.modified));

    let delete = |c: &Candidate, counter: &mut usize, bytes_freed: &mut u64| {
        if fs::remove_file(&c.path).is_ok() {
            *counter += 1;
            *bytes_freed = bytes_freed.saturating_add(c.size);
        }
    };

    candidates.retain(|c| {
        let age_ok = now
            .duration_since(c.modified)
            .map(|age| age <= max_age)
            .unwrap_or(true);
        if !age_ok {
            delete(c, &mut report.deleted_by_age, &mut report.bytes_freed);
        }
        age_ok
    });

    if candidates.len() > max_rotated_files {
        for c in candidates.split_off(max_rotated_files) {
            delete(&c, &mut report.deleted_by_count, &mut report.bytes_freed);
        }
    }

    let mut running_total: u64 = 0;
    let mut kept_any = false;
    for c in candidates {
        let next_total = running_total.saturating_add(c.size);
        if kept_any && next_total > max_total_bytes {
            delete(&c, &mut report.deleted_by_size, &mut report.bytes_freed);
            continue;
        }
        running_total = next_total;
        kept_any = true;
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    fn days(n: u64) -> Duration {
        Duration::from_secs(n * 86_400)
    }

    fn test_now() -> SystemTime {
        SystemTime::UNIX_EPOCH + days(100)
    }

    fn touch(dir: &Path, name: &str, size: usize, modified: SystemTime) {
        let path = dir.join(name);
        let mut f = File::create(&path).unwrap();
        if size > 0 {
            f.write_all(&vec![b'x'; size]).unwrap();
        }
        drop(f);
        let d = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        let ft = filetime::FileTime::from_unix_time(d.as_secs() as i64, d.subsec_nanos());
        filetime::set_file_mtime(&path, ft).unwrap();
    }

    fn enforce_test(
        dir: &Path,
        max_bytes: u64,
        max_days: u64,
        max_files: usize,
        now: SystemTime,
    ) -> RetentionReport {
        enforce_retention_with(dir, "daemon.log", max_bytes, days(max_days), max_files, now)
    }

    fn assert_counts(r: &RetentionReport, found: usize, age: usize, count: usize, size: usize) {
        assert_eq!(
            (
                r.rotated_found,
                r.deleted_by_age,
                r.deleted_by_count,
                r.deleted_by_size
            ),
            (found, age, count, size)
        );
    }

    #[test]
    fn age_cap_deletes_files_older_than_seven_days() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        touch(dir.path(), "daemon.log.2026-01-01", 100, now - days(10));
        touch(dir.path(), "daemon.log.2026-01-10", 100, now - days(1));
        touch(dir.path(), "daemon.log", 100, now);

        assert_counts(&enforce_test(dir.path(), 10_000, 7, 5, now), 2, 1, 0, 0);
        assert!(dir.path().join("daemon.log").exists());
        assert!(dir.path().join("daemon.log.2026-01-10").exists());
        assert!(!dir.path().join("daemon.log.2026-01-01").exists());
    }

    #[test]
    fn count_cap_keeps_newest_five() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        for i in 0..7 {
            let name = format!("daemon.log.2026-01-{:02}", 10 - i);
            touch(
                dir.path(),
                &name,
                100,
                now - Duration::from_secs(i as u64 * 3600),
            );
        }
        touch(dir.path(), "daemon.log", 100, now);

        assert_counts(&enforce_test(dir.path(), 10_000, 30, 5, now), 7, 0, 2, 0);
        let remaining = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("daemon.log."))
            .count();
        assert_eq!(remaining, 5);
    }

    #[test]
    fn size_cap_drops_oldest_when_over_max_total_bytes() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        for i in 0..4 {
            let name = format!("daemon.log.2026-01-{:02}", 10 - i);
            touch(
                dir.path(),
                &name,
                400,
                now - Duration::from_secs(i as u64 * 3600),
            );
        }
        touch(dir.path(), "daemon.log", 100, now);

        let report = enforce_test(dir.path(), 1000, 30, 50, now);
        assert_counts(&report, 4, 0, 0, 2);
        assert_eq!(report.bytes_freed, 800);
    }

    #[test]
    fn live_file_is_never_considered_for_deletion() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        touch(dir.path(), "daemon.log", 999, now - days(40));
        let report = enforce_test(dir.path(), 10, 7, 1, now);
        assert_eq!(report.rotated_found, 0);
        assert!(dir.path().join("daemon.log").exists());
    }

    #[test]
    fn sweep_is_idempotent_and_noop_on_clean_dir() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        touch(dir.path(), "daemon.log", 100, now);
        touch(dir.path(), "daemon.log.2026-01-09", 100, now);
        for report in [
            enforce_test(dir.path(), 10_000, 7, 5, now),
            enforce_test(dir.path(), 10_000, 7, 5, now),
        ] {
            assert_eq!(report.rotated_found, 1);
            assert_eq!(
                report.deleted_by_age + report.deleted_by_count + report.deleted_by_size,
                0
            );
        }
    }

    #[test]
    fn missing_directory_returns_empty_report_without_panicking() {
        assert_eq!(
            enforce_retention(Path::new("/this/path/does/not/exist"), "daemon.log"),
            RetentionReport::default()
        );
    }

    #[test]
    fn unrelated_files_in_log_dir_are_ignored() {
        let (dir, now) = (TempDir::new().unwrap(), test_now());
        let old = now - days(10);
        touch(dir.path(), "README.txt", 100, old);
        touch(dir.path(), "crash-budget.json", 100, old);
        touch(dir.path(), "daemon.log", 100, now);

        let report = enforce_test(dir.path(), 10_000, 7, 5, now);
        assert_eq!(report.rotated_found, 0);
        assert!(dir.path().join("README.txt").exists());
        assert!(dir.path().join("crash-budget.json").exists());
    }
}
