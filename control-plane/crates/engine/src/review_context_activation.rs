//! Production P113 bootstrap. The sole command is the fixed canonical gate in
//! this binary's source checkout. Callers supply only an admission CAS revision.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::Result;
use db::repos::review_context_admission::{
    self as admission, AdmissionState, GateAttestation, RuntimeLaneProof,
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
};

const GATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
const MAX_RUNTIME_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ActivationError {
    #[error("review_context_gate_source_unavailable")]
    SourceUnavailable,
    #[error("review_context_gate_failed")]
    GateFailed,
    #[error("review_context_gate_timeout")]
    Timeout,
    #[error("review_context_gate_output_limit")]
    OutputLimit,
    #[error("review_context_gate_runtime_proof_missing_or_invalid")]
    RuntimeProof,
    #[error("review_context_gate_source_changed")]
    SourceChanged,
}

struct Scratch {
    path: PathBuf,
}
impl Scratch {
    fn new() -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!(
            "chainworks-review-context-attestation-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        std::fs::create_dir(path.join("runtime"))?;
        std::fs::create_dir(path.join("gate"))?;
        Ok(Self { path })
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct RunningGate {
    child: Child,
    group: i32,
    settled: bool,
}
impl Drop for RunningGate {
    fn drop(&mut self) {
        if !self.settled {
            // Kill the entire fixed-gate process group on timeout/cancellation,
            // including Cargo/test descendants, before removing its scratch.
            unsafe {
                libc::kill(-self.group, libc::SIGKILL);
            }
            let _ = self.child.start_kill();
        }
    }
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn log_digest(mut stream: impl AsyncRead + Unpin) -> Result<String> {
    let mut digest = Sha256::new();
    let mut size = 0usize;
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        size = size
            .checked_add(count)
            .ok_or(ActivationError::OutputLimit)?;
        if size > MAX_LOG_BYTES {
            return Err(ActivationError::OutputLimit.into());
        }
        digest.update(&buffer[..count]);
    }
    Ok(hex(digest.finalize()))
}

async fn run_gate(mut command: Command, timeout: Duration) -> Result<(String, String)> {
    use std::os::unix::process::CommandExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command.as_std_mut().process_group(0);
    let mut child = command
        .spawn()
        .map_err(|_| ActivationError::SourceUnavailable)?;
    let group = child.id().ok_or(ActivationError::SourceUnavailable)? as i32;
    let stdout = child
        .stdout
        .take()
        .ok_or(ActivationError::SourceUnavailable)?;
    let stderr = child
        .stderr
        .take()
        .ok_or(ActivationError::SourceUnavailable)?;
    let mut running = RunningGate {
        child,
        group,
        settled: false,
    };
    let result = tokio::time::timeout(timeout, async {
        let (status, stdout, stderr) = tokio::try_join!(
            async { Ok::<_, anyhow::Error>(running.child.wait().await?) },
            log_digest(stdout),
            log_digest(stderr)
        )?;
        if !status.success() {
            return Err(ActivationError::GateFailed.into());
        }
        Ok::<_, anyhow::Error>((stdout, stderr))
    })
    .await
    .map_err(|_| ActivationError::Timeout)??;
    running.settled = true;
    Ok(result)
}

fn read_export<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| ActivationError::RuntimeProof)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > MAX_RUNTIME_BYTES
    {
        return Err(ActivationError::RuntimeProof.into());
    }
    serde_json::from_slice(&std::fs::read(path)?).map_err(|_| ActivationError::RuntimeProof.into())
}

fn runtime_proof(directory: &Path) -> Result<(admission::NativeBuild, Vec<RuntimeLaneProof>)> {
    let candidate: admission::NativeBuild = read_export(&directory.join("daemon.json"))?;
    if !candidate.matches_current_compilation() {
        return Err(ActivationError::RuntimeProof.into());
    }
    let mut lanes = Vec::new();
    for transport in ["files", "versioned_api"] {
        let lane: RuntimeLaneProof = read_export(&directory.join(format!("{transport}.json")))?;
        lane.validate().map_err(|_| ActivationError::RuntimeProof)?;
        if lane.transport != transport {
            return Err(ActivationError::RuntimeProof.into());
        }
        lanes.push(lane);
    }
    candidate
        .verify_lanes(&lanes)
        .map_err(|_| ActivationError::RuntimeProof)?;
    Ok((candidate, lanes))
}

async fn execute_attestation_gate(
    command: Command,
    timeout: Duration,
    scratch: &Scratch,
    expected_revision: i64,
    source_revision: String,
    source_tree_sha256: String,
    gate_script_sha256: String,
) -> Result<GateAttestation> {
    let started_at = chrono::Utc::now().to_rfc3339();
    let (stdout_sha256, stderr_sha256) = run_gate(command, timeout).await?;
    let (candidate, runtime_proof) = runtime_proof(&scratch.path.join("runtime"))?;
    if !candidate.matches_linked_program()? || candidate.source_tree_sha256 != source_tree_sha256 {
        return Err(ActivationError::RuntimeProof.into());
    }
    let receipt = GateAttestation {
        schema_version: "review_context_gate_attestation_v1".into(),
        contract_version: admission::CONTRACT_VERSION,
        cutover_policy_revision: admission::CUTOVER_POLICY_REVISION.into(),
        gate: "review-context".into(),
        exit_code: 0,
        expected_revision,
        source_revision,
        source_tree_sha256,
        build_identity: admission::executing_build_identity()?.into(),
        gate_daemon_build: Some(candidate),
        gate_script_sha256,
        stdout_sha256,
        stderr_sha256,
        started_at,
        completed_at: chrono::Utc::now().to_rfc3339(),
        runtime_proof,
    };
    receipt.validate()?;
    Ok(receipt)
}

fn source_fingerprint(root: &Path) -> Result<String> {
    admission::source_fingerprint(root)
}

fn trusted_source_root() -> Result<PathBuf> {
    // This path is fixed at build time, rather than supplied through an MCP
    // argument or a provider-controlled run/worktree path.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .ok_or(ActivationError::SourceUnavailable)?;
    root.canonicalize()
        .map_err(|_| ActivationError::SourceUnavailable.into())
}

async fn source_revision(root: &Path) -> Result<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new("/usr/bin/git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "HEAD"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| ActivationError::SourceUnavailable)??;
    let revision = String::from_utf8(output.stdout)
        .map_err(|_| ActivationError::SourceUnavailable)?
        .trim()
        .to_owned();
    if !output.status.success()
        || ![40, 64].contains(&revision.len())
        || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(ActivationError::SourceUnavailable.into());
    }
    Ok(revision)
}

/// Execute the actual canonical provider-free gate, consume both real runtime
/// exports, bind source/log digests and atomically enable against the requested
/// revision. No workflow, stage, sourceproof or live run is manufactured.
pub async fn attest_and_enable(
    pool: &SqlitePool,
    expected_revision: i64,
) -> Result<AdmissionState> {
    let state = admission::readback(pool).await?;
    if state.enabled
        && expected_revision.checked_add(1) == Some(state.revision)
        && state
            .gate_attestation
            .as_ref()
            .is_some_and(|proof| proof.accepted_revision == state.revision)
    {
        admission::check_admission(pool, Some(1)).await?;
        return Ok(state);
    }
    if state.revision != expected_revision {
        return Err(admission::AdmissionError::RevisionConflict.into());
    }
    let root = trusted_source_root()?;
    let scratch = Scratch::new()?;
    let before = source_fingerprint(&root)?;
    if before != admission::compiled_source_fingerprint() {
        return Err(ActivationError::SourceChanged.into());
    }
    let revision = source_revision(&root).await?;
    let script = root.join("scripts/test-gate.sh");
    let script_hash = db::evidence_spool::sha256_hex(&std::fs::read(&script)?);
    let mut command = Command::new("/bin/bash");
    command
        .arg(script)
        .arg("review-context")
        .current_dir(&root)
        .env(
            "CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT",
            scratch.path.join("runtime"),
        )
        .env("CHAINWORKS_GATE_REPORT_DIR", scratch.path.join("gate"));
    command
        .env("CHAINWORKS_GATE_REPORT_ROOT", scratch.path.join("gate"))
        .env(
            "CHAINWORKS_REVIEW_CONTEXT_ARCHIVE_REPORT",
            scratch.path.join("archive-replay.json"),
        )
        .env("RUST_MIN_STACK", "8388608")
        .env(
            "CHAINWORKS_REVIEW_CONTEXT_GATE_PROFILE",
            admission::canonical_gate_profile(),
        );
    // The Xcode embed phase sets this compile-time daemon input before signing.
    match option_env!("GIT_SHA") {
        Some(revision) => command.env("GIT_SHA", revision),
        None => command.env_remove("GIT_SHA"),
    };
    command.env_remove("CHAINWORKS_VALIDATE_RUNTIME_EXPORTS");
    let receipt = execute_attestation_gate(
        command,
        GATE_TIMEOUT,
        &scratch,
        expected_revision,
        revision.clone(),
        before.clone(),
        script_hash,
    )
    .await?;
    if before != source_fingerprint(&root)? || revision != source_revision(&root).await? {
        return Err(ActivationError::SourceChanged.into());
    }
    admission::attest_gate_and_enable(pool, expected_revision, &receipt).await
}

#[cfg(test)]
mod tests;
