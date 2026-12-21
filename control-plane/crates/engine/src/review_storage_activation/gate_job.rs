//! A dropped request closes the owner's pipe. The daemon retains its wait handle
//! and the external native supervisor holds the per-database lock until teardown.
use super::ActivationError;
use anyhow::{Context, Result};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    process::{ChildStdin, Command},
    sync::watch,
    time::{timeout, Instant},
};

const CLEANUP_BUDGET: Duration = Duration::from_secs(90);
pub(super) static JOBS: LazyLock<GateJobs> = LazyLock::new(GateJobs::default);

type ControlPipe = Arc<Mutex<Option<ChildStdin>>>;

struct CancelOnDrop(ControlPipe);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Passed,
    Failed,
    Busy,
    Hold,
}
impl Outcome {
    fn result(self) -> Result<()> {
        match self {
            Self::Passed => Ok(()),
            Self::Failed => Err(ActivationError::GateFailed.into()),
            Self::Busy => Err(ActivationError::Conflict.into()),
            Self::Hold => Err(ActivationError::CleanupUnconfirmed.into()),
        }
    }
}

#[derive(Clone)]
struct Active {
    pipe: ControlPipe,
    finished: watch::Receiver<Option<Outcome>>,
}
impl Active {
    async fn wait(&mut self) -> Outcome {
        self.finished
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|result| *result)
            .unwrap_or(Outcome::Hold)
    }

    async fn drain(&mut self) -> Result<()> {
        self.pipe.lock().unwrap().take();
        let result = timeout(CLEANUP_BUDGET, self.wait()).await;
        if matches!(result, Ok(Outcome::Passed | Outcome::Failed)) {
            return Ok(());
        }
        Err(ActivationError::CleanupUnconfirmed.into())
    }
}

#[derive(Default)]
struct State {
    stopping: bool,
    active: Option<Active>,
}
#[derive(Default)]
pub(super) struct GateJobs(Mutex<State>);

impl GateJobs {
    fn launch(&self, mut command: Command) -> Result<Active> {
        let mut state = self.0.lock().unwrap();
        if state.stopping {
            return Err(ActivationError::Conflict.into());
        }
        if let Some(previous) = &state.active {
            match *previous.finished.borrow() {
                None => return Err(ActivationError::Conflict.into()),
                Some(Outcome::Hold) => return Err(ActivationError::CleanupUnconfirmed.into()),
                _ => {}
            }
        }
        let mut child = command
            .spawn()
            .context("launch review storage attestation owner")?;
        let (done, finished) = watch::channel(None);
        let active = Active {
            pipe: Arc::new(Mutex::new(child.stdin.take())),
            finished,
        };
        // This wait survives caller abort. On abrupt daemon exit all writer FDs
        // close and the out-of-process supervisor still owns its physical drain.
        tokio::spawn(async move {
            let outcome = match child.wait().await.ok().and_then(|s| s.code()) {
                Some(0) => Outcome::Passed,
                Some(10) => Outcome::Failed,
                Some(73) => Outcome::Busy,
                _ => Outcome::Hold,
            };
            done.send_replace(Some(outcome));
        });
        state.active = Some(active.clone());
        Ok(active)
    }

    pub(super) async fn run(
        &self,
        root: &Path,
        directory: &Path,
        executable: &Path,
        budget: Duration,
        database: &Path,
    ) -> Result<()> {
        let deadline = Instant::now() + budget;
        anyhow::ensure!(
            database.is_absolute(),
            "attestation requires a file database"
        );
        // Preserve the production probe's refusal of ambiguous fixture or PG
        // overrides even though no such variables enter the gate environment.
        if std::env::vars_os().any(|(key, _)| {
            let k = key.to_string_lossy();
            k.to_ascii_uppercase().starts_with("PG")
                || matches!(
                    k.as_ref(),
                    "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG"
                        | "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"
                )
        }) {
            return Err(ActivationError::ProofRequired.into());
        }
        let home = dirs::home_dir().context("attestation home unavailable")?;
        let path = std::env::join_paths(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
            ]
            .iter()
            .map(std::path::PathBuf::from)
            .chain([home.join(".cargo/bin")]),
        )?;
        let mut owner = Command::new("/usr/bin/python3");
        owner
            .env_clear()
            .arg("-I")
            .arg(root.join("scripts/review-storage-attestation.py"))
            .arg(database)
            .arg(budget.as_secs_f64().to_string())
            .env("PATH", path)
            .env("HOME", home)
            .env(
                "CHAINWORKS_GATE_REPORT_ROOT",
                directory.join("scratch-reports"),
            )
            .env("CHAINWORKS_REVIEW_STORAGE_REPORT_DIR", directory)
            .env(
                "CHAINWORKS_REVIEW_STORAGE_BUDGETS",
                directory.join("budgets.json"),
            )
            .env("CHAINWORKS_REVIEW_STORAGE_BINARY", executable)
            .env(
                "CHAINWORKS_REVIEW_STORAGE_CREDENTIAL_MODE",
                "provisioned-read-only",
            )
            .env("CHAINWORKS_AUTO_CACHE_CLEANUP", "0")
            .env("CHAINWORKS_CARGO_SCCACHE", "0")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(
                directory.join("attestation-owner-errors.log"),
            )?);
        for key in ["MODE", "CHAINWORKS_REVIEW_STORAGE_CONFIG"] {
            if let Some(value) = std::env::var_os(key) {
                owner.env(key, value);
            }
        }
        let mut active = self.launch(owner)?;
        let _cancel_on_drop = CancelOnDrop(active.pipe.clone());
        match tokio::time::timeout_at(deadline, active.wait()).await {
            Ok(outcome) => outcome.result(),
            Err(_) => {
                active.drain().await?;
                Err(ActivationError::GateFailed.into())
            }
        }
    }

    pub(super) fn stop(&self) {
        let mut state = self.0.lock().unwrap();
        state.stopping = true;
        if let Some(active) = &state.active {
            active.pipe.lock().unwrap().take();
        }
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        self.stop();
        let active = self.0.lock().unwrap().active.clone();
        if let Some(mut active) = active {
            active.drain().await?;
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
