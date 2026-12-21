use super::*;
use std::{fs, process::Child, sync::Arc};
use tempfile::TempDir;
use tokio::time::sleep;

// Both public Bash entries, the scratch wrapper, attestation owner and its
// separate session run from the private tree. Only the successful wrapper
// fixture pairs the simulated matrix with a matching simulated replay.
const GATE: &str = r#"
import os, runpy, sys
from pathlib import Path
d = Path(os.environ["CHAINWORKS_REVIEW_STORAGE_REPORT_DIR"])
if (d / "complete").exists():
    (d / "fixture-output").write_bytes(b"finished")
    sys.exit(0)
os.environ.pop("CHAINWORKS_REVIEW_STORAGE_CONTAINER_OWNER", None)  # same handoff as gate main
run = runpy.run_path(str(Path(__file__).with_name("gate-functions.py")))["run"]
run([sys.executable, str(Path(__file__).with_name("stage.py")), str(d)], d / "measured.log", timeout=20)
"#;
const STAGE: &str = r#"
import os, runpy, subprocess, sys, time
from pathlib import Path
d = Path(sys.argv[1])
scripts = Path(__file__).parent
Session = runpy.run_path(str(scripts/'review-storage-process.py'))['SessionProcess']
if (d / 'early-success').exists():
    import json, uuid
    registries = json.loads(os.environ["CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES"])
    assert len(registries) == 2, "inner and outer native owners are required"
    outer = Path(registries[0])
    nonce = uuid.uuid4().hex
    sibling = int((d/"sibling-pid").read_text())
    (outer/f"request.{nonce}.{os.getpid()}.{sibling}").touch()
    deadline = time.monotonic() + 4
    while not (outer/("rejected."+nonce)).exists():
        assert time.monotonic() < deadline
        time.sleep(.005)
    (d/"foreign-hint-rejected").touch()
    creator = Session([sys.executable, str(scripts/'creator.py'), str(d)], start_new_session=True)
    sys.exit(creator.wait(timeout=5))
if (d / "unregistered-creator").exists():
    # An uncooperative tool drops every registry and exits, stranding a new
    # session that holds the *inner* measured log rather than the owner's log.
    subprocess.run([sys.executable, str(scripts/'creator.py'), str(d)],
                   env={"PATH":"/usr/bin:/bin"}, check=True)
else:
    Session([sys.executable, str(scripts/"worker.py"), str(d)], start_new_session=True)
deadline = time.monotonic() + 22
while not (d / "rescue").exists() and time.monotonic() < deadline: time.sleep(.02)
"#;
const CREATOR: &str = r#"
import os, subprocess, sys, time
from pathlib import Path
assert "CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES" not in os.environ
assert "CHAINWORKS_REVIEW_STORAGE_CONTAINER_OWNER" not in os.environ
assert os.read(0, 1) == b""  # The daemon's control FD never enters the workload.
d = Path(sys.argv[1])
subprocess.Popen([sys.executable, str(Path(__file__).with_name("worker.py")), str(d)], start_new_session=True)
deadline = time.monotonic() + 4
while not (d/"ready").exists() and time.monotonic() < deadline: time.sleep(.02)
"#;
const LEAF: &str = r#"
import fcntl, sys, time
from pathlib import Path
d = Path(sys.argv[1])
with (d/"lease").open("w") as f:
    fcntl.flock(f, fcntl.LOCK_EX)
    (d / "ready").touch()
    deadline = time.monotonic() + 22
    while not (d / "rescue").exists() and time.monotonic() < deadline: time.sleep(.02)
"#;

struct Fixture {
    temp: TempDir,
    sibling: Child,
    jobs: Arc<GateJobs>,
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let scripts = temp.path().join("scripts");
        let sibling_dir = temp.path().join("sibling");
        fs::create_dir(&scripts).unwrap();
        fs::create_dir(&sibling_dir).unwrap();
        let src = crate::review_storage_activation::source_root()
            .unwrap()
            .join("scripts");
        // The real PostgreSQL harness reads the command catalog on import.
        let catalog = "control-plane/crates/db/src/session_store/relational/catalog.json";
        let target = temp.path().join(catalog);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(src.parent().unwrap().join(catalog), target).unwrap();
        for name in [
            "test-gate.sh",
            "with-build-scratch",
            "review-storage-gate.sh",
            "review-storage-process.py",
            "review-storage-postgres.py",
            "review-storage-attestation.py",
            "review-storage-v6.py",
            "review-storage-window.py",
            "review-storage-observation.py",
            "review-storage-execution-readback.py",
            "review-storage-native-qualification.py",
        ] {
            fs::copy(src.join(name), scripts.join(name)).unwrap();
        }
        fs::copy(
            src.join("review-storage-gate.py"),
            scripts.join("gate-functions.py"),
        )
        .unwrap();
        fs::write(scripts.join("stage.py"), STAGE).unwrap();
        fs::write(scripts.join("creator.py"), CREATOR).unwrap();
        fs::write(scripts.join("review-storage-gate.py"), GATE).unwrap();
        fs::write(scripts.join("worker.py"), LEAF).unwrap();
        let sibling = std::process::Command::new("/usr/bin/python3")
            .arg(scripts.join("worker.py"))
            .arg(&sibling_dir)
            .spawn()
            .unwrap();
        fs::write(temp.path().join("sibling-pid"), sibling.id().to_string()).unwrap();
        wait_ready(&sibling_dir).await;
        Self {
            temp,
            sibling,
            jobs: Arc::default(),
        }
    }

    fn launch(&self, budget: Duration) -> tokio::task::JoinHandle<Result<()>> {
        let root = self.temp.path().to_owned();
        let jobs = self.jobs.clone();
        tokio::spawn(async move {
            jobs.run(
                &root,
                &root,
                Path::new("/usr/bin/false"),
                budget,
                &root.join("fixture.db"),
            )
            .await
        })
    }

    fn check(&mut self) {
        assert!(self.sibling.try_wait().unwrap().is_none());
        assert!(!released(&self.temp.path().join("sibling")));
        assert!(
            released(self.temp.path()),
            "separate-session worker still holds its physical lease"
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for dir in [
            self.temp.path().to_owned(),
            self.temp.path().join("sibling"),
        ] {
            let _ = fs::write(dir.join("rescue"), "");
        }
        self.sibling.wait().unwrap();
        let limit = std::time::Instant::now() + Duration::from_secs(2);
        while self.temp.path().join("ready").exists()
            && !released(self.temp.path())
            && std::time::Instant::now() < limit
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn released(dir: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(dir.join("lease")).unwrap();
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

async fn wait_ready(dir: &Path) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !dir.join("ready").exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fixture worker must have acquired the lease");
}

#[tokio::test]
async fn public_wrapper_timeout_releases_only_the_job() {
    let mut f = Fixture::new().await;
    let job = f.launch(Duration::from_secs(2));
    wait_ready(f.temp.path()).await;
    assert!(job.await.unwrap().is_err());
    f.check();
}

#[tokio::test]
async fn public_wrapper_caller_abort_releases_only_the_job() {
    let mut f = Fixture::new().await;
    let job = f.launch(Duration::from_secs(60));
    wait_ready(f.temp.path()).await;
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(8), f.jobs.shutdown())
        .await
        .unwrap()
        .unwrap();
    f.check();
}

#[tokio::test]
async fn public_wrapper_normal_completion() {
    let f = Fixture::new().await;
    fs::write(
        f.temp.path().join("scripts/review-storage-v6.py"),
        r#"
def verify_qualification(directory):
    assert (directory / "fixture-output").read_bytes() == b"finished"
    (directory / "fixture-replayed").touch()
"#,
    )
    .unwrap();
    fs::write(f.temp.path().join("complete"), "").unwrap();
    f.launch(Duration::from_secs(10)).await.unwrap().unwrap();
    assert!(f.temp.path().join("fixture-replayed").is_file());
}

#[tokio::test]
async fn public_wrapper_rejects_zero_exit_without_the_registered_receipt() {
    let f = Fixture::new().await;
    let root = f.temp.path();
    fs::write(root.join("complete"), "").unwrap();
    let result = f.launch(Duration::from_secs(10)).await.unwrap();
    assert_eq!(result.unwrap_err().to_string(), "review_storage_gate_failed");
    assert!(root.join("fixture-output").is_file());
    assert!(!root.join("receipt.json").exists());
    let errors = fs::read_to_string(root.join("attestation-owner-errors.log")).unwrap();
    assert!(errors.contains("review_storage_v6_replay_failed: FileNotFoundError"));
}

#[tokio::test]
async fn public_wrapper_shutdown_joins_and_blocks_later_placement() {
    let mut f = Fixture::new().await;
    let job = f.launch(Duration::from_secs(60));
    wait_ready(f.temp.path()).await;
    assert_eq!(
        f.launch(Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap_err()
            .to_string(),
        "review_storage_admission_conflict"
    );
    f.jobs.shutdown().await.unwrap();
    assert_eq!(
        job.await.unwrap().unwrap_err().to_string(),
        "review_storage_gate_failed"
    );
    f.check();
    assert_eq!(
        f.launch(Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap_err()
            .to_string(),
        "review_storage_admission_conflict"
    );
}

#[tokio::test]
async fn stale_unconfirmed_ownership_blocks_restart_without_a_launch() {
    let f = Fixture::new().await;
    let marker = f.temp.path().join("fixture.db.review-storage-attestation");
    fs::write(&marker, "previous report").unwrap();
    for _ in 0..2 {
        assert_eq!(
            f.launch(Duration::from_secs(3))
                .await
                .unwrap()
                .unwrap_err()
                .to_string(),
            "review_storage_attestation_cleanup_unconfirmed"
        );
        assert!(!f.temp.path().join("ready").exists());
    }
    assert_eq!(fs::read_to_string(marker).unwrap(), "previous report");
    assert!(f.jobs.shutdown().await.is_err());
}

#[tokio::test]
async fn idle_attestation_shutdown_finishes_immediately() {
    tokio::time::timeout(Duration::from_millis(100), GateJobs::default().shutdown())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn restarted_owner_cannot_launch_over_an_active_database_lease() {
    let mut f = Fixture::new().await;
    let job = f.launch(Duration::from_secs(60));
    wait_ready(f.temp.path()).await;
    let root = f.temp.path();
    let next = root.join("next");
    fs::create_dir(&next).unwrap();
    // Without the database lock this second wrapper would reach replay.
    fs::write(next.join("complete"), "").unwrap();
    let other = GateJobs::default();
    let error = other
        .run(
            root,
            &next,
            Path::new("/usr/bin/false"),
            Duration::from_secs(4),
            &root.join("fixture.db"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "review_storage_admission_conflict");
    f.jobs.shutdown().await.unwrap();
    assert!(job.await.unwrap().is_err());
    f.check();
}

#[tokio::test]
async fn successful_nested_gate_with_live_orphan_rejects_receipt_and_drains() {
    let mut f = Fixture::new().await;
    fs::write(f.temp.path().join("early-success"), "").unwrap();
    let result = f.launch(Duration::from_secs(8)).await.unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "review_storage_gate_failed"
    );
    assert!(f.temp.path().join("foreign-hint-rejected").is_file());
    f.check();
}

#[tokio::test]
async fn unresolved_inner_log_holder_keeps_placement_on_hold() {
    let mut f = Fixture::new().await;
    fs::write(f.temp.path().join("unregistered-creator"), "").unwrap();
    let job = f.launch(Duration::from_secs(2));
    wait_ready(f.temp.path()).await;
    assert_eq!(
        job.await.unwrap().unwrap_err().to_string(),
        "review_storage_attestation_cleanup_unconfirmed"
    );
    assert!(
        !released(f.temp.path()),
        "unproven PID must never authorize a signal"
    );
    assert!(f.sibling.try_wait().unwrap().is_none());
    assert_eq!(
        f.launch(Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap_err()
            .to_string(),
        "review_storage_attestation_cleanup_unconfirmed"
    );
}
