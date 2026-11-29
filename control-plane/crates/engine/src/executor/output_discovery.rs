use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tracing::{info, warn};

use crate::contracts::{CapturedOutput, DeclaredOutput, TaskValidationSummary};
use crate::git_manifest::GitManifestStatus;
use db::repos::artifact_contracts;
use domain::agent::AgentOutputSettlement;
use domain::artifact_contracts::{known_contract_id, ActiveArtifactGenerationInput};
use domain::code_writer_completion::CodeWriterOutputSettlementRow;
use domain::discovery::{
    DiscoveryFilesystem, DiscoveryPathKind, ExpectedOutputSpec, ExpectedPathBaselineStatus,
    NoopDiscoveryOperationRecorder, OutputDiscoveryDecision, OutputDiscoveryProvenance,
    OutputDiscoveryReason, OutputDiscoveryStatus, OutputReusePolicy, OutputRootClass,
    PrePromptExpectedOutputContext, PrePromptExpectedOutputMetadata, SourceGenerationOwner,
    StdDiscoveryFilesystem,
};

use domain::ids::RunId;

use super::{
    enum_snake_value, extract_contract_status_from_file, p090_settlement_decision,
    p090_settlement_rejection_reason, p090_settlement_source_kind, sha256_digest,
    GeneratedRunStateOutput,
};

pub(super) fn write_discovered_output(
    path: &str,
    content: &[u8],
    trusted_output_root: Option<&Path>,
) -> Result<()> {
    #[cfg(unix)]
    if let Some(root) = trusted_output_root {
        return write_discovered_output_under_trusted_root_dirfd_unix(path, content, root);
    }
    #[cfg(unix)]
    return write_discovered_output_dirfd_unix(path, content);
    #[cfg(not(unix))]
    {
        let _ = trusted_output_root;
        // Non-Unix fallback: dirfd/openat unavailable; use pre-check defense-in-depth.
        let path_obj = std::path::Path::new(path);
        if let Ok(meta) = std::fs::symlink_metadata(path_obj) {
            if meta.file_type().is_symlink() {
                anyhow::bail!(
                    "sec-001: output path is a symlink; refusing write to prevent \
                     escape from run meta-root; path={path}"
                );
            }
        }
        if let Some(parent) = path_obj.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path_obj, content)?;
        Ok(())
    }
}

pub(super) fn trusted_output_root_for_run(run: &domain::run::Run) -> PathBuf {
    trusted_output_root(
        &run.workspace_root,
        &run.artifact_root,
        run.chainworks_meta_root.as_deref(),
    )
}

pub(super) fn trusted_output_root(
    workspace_root: &str,
    artifact_root: &str,
    chainworks_meta_root: Option<&str>,
) -> PathBuf {
    if let Some(meta_root) = chainworks_meta_root {
        let meta_root = PathBuf::from(meta_root);
        return if meta_root.is_absolute() {
            meta_root
        } else {
            Path::new(workspace_root).join(meta_root)
        };
    }

    PathBuf::from(artifact_root)
}

/// Materialize an output below an already-trusted run artifact root.
///
/// The daemon can open the configured root through its security-scoped access,
/// while an absolute root-to-target dirfd walk can be rejected by macOS at an
/// intermediate directory such as `Documents`. Once the root descriptor is
/// acquired, every descendant component is still opened with `O_NOFOLLOW`.
#[cfg(unix)]
fn write_discovered_output_under_trusted_root_dirfd_unix(
    path: &str,
    content: &[u8],
    trusted_output_root: &Path,
) -> Result<()> {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    let target = Path::new(path);
    let relative = target.strip_prefix(trusted_output_root).with_context(|| {
        format!(
            "sec-001: output path escapes trusted artifact root; path={}, root={}",
            target.display(),
            trusted_output_root.display()
        )
    })?;
    let mut components = relative.components();
    let file_name = components.next_back().ok_or_else(|| {
        anyhow::anyhow!(
            "sec-001: output path must name a file below trusted artifact root; path={}",
            target.display()
        )
    })?;
    let file_name = match file_name {
        std::path::Component::Normal(name) => {
            CString::new(name.as_encoded_bytes()).map_err(|_| {
                anyhow::anyhow!(
                    "sec-001: filename contains an embedded null byte; path={}",
                    target.display()
                )
            })?
        }
        _ => anyhow::bail!(
            "sec-001: output path must not end with a special component; path={}",
            target.display()
        ),
    };
    let parent_components = components
        .map(|component| match component {
            std::path::Component::Normal(name) => {
                CString::new(name.as_encoded_bytes()).map_err(|_| {
                    anyhow::anyhow!(
                        "sec-001: output path contains an embedded null byte; path={}",
                        target.display()
                    )
                })
            }
            _ => Err(anyhow::anyhow!(
                "sec-001: output path must remain below trusted artifact root; path={}",
                target.display()
            )),
        })
        .collect::<Result<Vec<_>>>()?;

    let root_cstr =
        CString::new(trusted_output_root.as_os_str().as_encoded_bytes()).map_err(|_| {
            anyhow::anyhow!(
                "sec-001: trusted artifact root contains an embedded null byte; root={}",
                trusted_output_root.display()
            )
        })?;
    let root_fd = unsafe {
        libc::open(
            root_cstr.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        anyhow::bail!(
            "sec-001: failed to open trusted artifact root {}; error={}",
            trusted_output_root.display(),
            std::io::Error::last_os_error()
        );
    }
    let mut current_owned: OwnedFd = unsafe { OwnedFd::from_raw_fd(root_fd) };

    for component in parent_components {
        let current_fd = current_owned.as_raw_fd();
        let next_fd = unsafe {
            libc::openat(
                current_fd,
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next_fd >= 0 {
            current_owned = unsafe { OwnedFd::from_raw_fd(next_fd) };
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOENT) {
            anyhow::bail!(
                "sec-001: trusted-root walk refused component {:?} in path={}; error={error}",
                component,
                target.display()
            );
        }
        let created = unsafe { libc::mkdirat(current_fd, component.as_ptr(), 0o700) };
        if created < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
            anyhow::bail!(
                "sec-001: mkdirat failed below trusted artifact root for component {:?}; path={}, error={}",
                component,
                target.display(),
                std::io::Error::last_os_error()
            );
        }
        let retry_fd = unsafe {
            libc::openat(
                current_fd,
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if retry_fd < 0 {
            anyhow::bail!(
                "sec-001: openat retry failed below trusted artifact root for component {:?}; path={}, error={}",
                component,
                target.display(),
                std::io::Error::last_os_error()
            );
        }
        current_owned = unsafe { OwnedFd::from_raw_fd(retry_fd) };
    }

    let file_fd = unsafe {
        libc::openat(
            current_owned.as_raw_fd(),
            file_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600u32,
        )
    };
    if file_fd < 0 {
        anyhow::bail!(
            "sec-001: trusted-root write refused final file; path={}, error={}",
            target.display(),
            std::io::Error::last_os_error()
        );
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(file_fd) };
    file.write_all(content).map_err(|error| {
        anyhow::anyhow!(
            "sec-001: trusted-root write failed; path={}, error={error}",
            target.display()
        )
    })
}

/// SEC-001: Materialize output bytes to an absolute path using a per-component
/// dirfd walk with depth-aware symlink enforcement.
///
/// Algorithm:
///   1. Open "/" as the root anchor (trusted; cannot be a symlink).
///   2. For each directory component of the declared parent path:
///      • Depth 0 only (the first real component, e.g., "tmp", "var", "Users"):
///        opened WITHOUT O_NOFOLLOW to allow OS-managed symlinks such as macOS
///        /tmp → /private/tmp and /var → /private/var that are not attacker-controlled.
///      • Depth ≥ 1: opened WITH O_NOFOLLOW so any attacker-controlled symlink
///        in the path causes an immediate ELOOP/ENOTDIR failure at open time.
///        This closes the depth-1 escape window (e.g., /tmp/<symlink>/output.json)
///        where the second path component was previously also allowed to follow symlinks.
///      • If ENOENT, create the directory with `mkdirat` (mode 0o700) then
///        retry openat. EEXIST on mkdirat is benign (concurrent creation).
///      • Any other error (including ELOOP for a symlink at depth ≥ 2) is fatal.
///   3. Open the final file component relative to the parent dirfd using
///      `openat(parent_fd, name, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW
///      | O_CLOEXEC, 0o600)` and write content.
///
/// There is no separate pre-check or canonicalization step: O_NOFOLLOW at depth ≥ 2
/// enforces boundary inline, closing the TOCTOU window that would exist in a
/// check-then-canonicalize-then-open sequence.
#[cfg(unix)]
pub(super) fn write_discovered_output_dirfd_unix(path: &str, content: &[u8]) -> Result<()> {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    let path_obj = std::path::Path::new(path);
    if !path_obj.is_absolute() {
        anyhow::bail!("sec-001: output path must be absolute for safe dirfd walk; path={path}");
    }
    let file_name_os = path_obj.file_name().ok_or_else(|| {
        anyhow::anyhow!("sec-001: output path has no filename component; path={path}")
    })?;
    let file_name_cstr = CString::new(file_name_os.as_encoded_bytes()).map_err(|_| {
        anyhow::anyhow!("sec-001: filename contains an embedded null byte; path={path}")
    })?;
    let parent = path_obj
        .parent()
        .ok_or_else(|| anyhow::anyhow!("sec-001: output path has no parent; path={path}"))?;

    // SEC-001: Build component list from the raw declared parent. No pre-check or
    // canonicalization is performed here; boundary enforcement is provided inline by
    // O_NOFOLLOW at depth ≥ 2 during the walk below.
    let dir_components: Vec<CString> = parent
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => CString::new(s.as_encoded_bytes()).ok(),
            _ => None,
        })
        .collect();

    // Step 1: open the root "/" as the trusted anchor.
    // SAFETY: "/" is a static null-terminated string; open returns -1 on error.
    let root_fd = unsafe {
        libc::open(
            b"/\0".as_ptr().cast::<libc::c_char>(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        anyhow::bail!(
            "sec-001: failed to open root directory; error={}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: root_fd is valid (checked above); OwnedFd takes ownership and closes on drop.
    let mut current_owned: OwnedFd = unsafe { OwnedFd::from_raw_fd(root_fd) };

    // Step 2: walk each directory component with depth-aware O_NOFOLLOW.
    // Depth 0 only allows platform-managed symlinks (macOS /tmp → /private/tmp,
    // /var → /private/var). Depth ≥ 1 enforces O_NOFOLLOW to block attacker-controlled
    // symlinks at open time (ELOOP/ENOTDIR), closing the depth-1 escape window where
    // a path like /tmp/<symlink>/output.json could previously escape the run root.
    for (depth, component_cstr) in dir_components.iter().enumerate() {
        let cur_fd = current_owned.as_raw_fd();
        let nofollow_flag = if depth < 1 { 0 } else { libc::O_NOFOLLOW };
        // SAFETY: cur_fd is open; component_cstr is a valid null-terminated C string.
        let new_fd = unsafe {
            libc::openat(
                cur_fd,
                component_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | nofollow_flag | libc::O_CLOEXEC,
            )
        };
        if new_fd >= 0 {
            // SAFETY: new_fd is valid.
            current_owned = unsafe { OwnedFd::from_raw_fd(new_fd) };
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            // Directory does not yet exist — create it relative to the current anchor.
            // SAFETY: cur_fd open; component_cstr valid.
            let ret = unsafe { libc::mkdirat(cur_fd, component_cstr.as_ptr(), 0o700) };
            if ret < 0 {
                let mkdir_err = std::io::Error::last_os_error();
                // EEXIST is benign: a concurrent task created the directory first.
                if mkdir_err.raw_os_error() != Some(libc::EEXIST) {
                    anyhow::bail!(
                        "sec-001: mkdirat failed for component {:?} in path={path}; \
                         error={mkdir_err}",
                        component_cstr
                    );
                }
            }
            // Retry openat now that the directory is guaranteed to exist.
            // SAFETY: cur_fd open; component_cstr valid.
            let retry_fd = unsafe {
                libc::openat(
                    cur_fd,
                    component_cstr.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | nofollow_flag | libc::O_CLOEXEC,
                )
            };
            if retry_fd < 0 {
                anyhow::bail!(
                    "sec-001: openat retry after mkdirat failed for component {:?} \
                     in path={path}; error={}",
                    component_cstr,
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: retry_fd is valid.
            current_owned = unsafe { OwnedFd::from_raw_fd(retry_fd) };
        } else {
            // ELOOP (symlink at depth ≥ 2), ENOTDIR, permission, or other error — reject.
            anyhow::bail!(
                "sec-001: openat refused component {:?} in path={path}; \
                 error={err} (O_NOFOLLOW blocked possible symlink escape)",
                component_cstr
            );
        }
    }

    // Step 3: open the final file relative to the parent dirfd.
    // O_NOFOLLOW | O_CREAT | O_TRUNC | O_WRONLY | O_CLOEXEC with mode 0o600.
    // SAFETY: current_owned is open and is the parent directory; file_name_cstr valid.
    let file_fd = unsafe {
        libc::openat(
            current_owned.as_raw_fd(),
            file_name_cstr.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600u32,
        )
    };
    if file_fd < 0 {
        anyhow::bail!(
            "sec-001: openat O_NOFOLLOW failed opening output file (possible \
             symlink at final component); path={path}, error={}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: file_fd is valid; File takes ownership and closes the fd on drop.
    let mut file = unsafe { std::fs::File::from_raw_fd(file_fd) };
    file.write_all(content)
        .map_err(|e| anyhow::anyhow!("sec-001: write failed; path={path}, error={e}"))
}

/// SEC-001: Create all components of `path` using mkdirat/openat with depth-aware
/// O_NOFOLLOW enforcement (same policy as `write_discovered_output_dirfd_unix`).
/// Returns an owned fd pointing at the final directory.
///
/// Depth 0 only allows OS-managed symlinks (/tmp, /var on macOS).
/// Depth ≥ 1 rejects attacker-controlled symlinks at open time (closes depth-1 escape).
#[cfg(unix)]
pub(super) fn sec001_mkdirall_dirfd_unix(
    path: &std::path::Path,
) -> Result<std::os::unix::io::OwnedFd> {
    use std::ffi::CString;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    if !path.is_absolute() {
        anyhow::bail!("sec-001: path must be absolute; path={}", path.display());
    }
    let components: Vec<CString> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => CString::new(s.as_encoded_bytes()).ok(),
            _ => None,
        })
        .collect();

    // SAFETY: "/" is a static null-terminated string; open returns -1 on error.
    let root_fd = unsafe {
        libc::open(
            b"/\0".as_ptr().cast::<libc::c_char>(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        anyhow::bail!(
            "sec-001: failed to open root; error={}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: root_fd is valid; OwnedFd takes ownership.
    let mut current_owned: OwnedFd = unsafe { OwnedFd::from_raw_fd(root_fd) };

    for (depth, component_cstr) in components.iter().enumerate() {
        let cur_fd = current_owned.as_raw_fd();
        let nofollow_flag = if depth < 1 { 0 } else { libc::O_NOFOLLOW };
        // SAFETY: cur_fd is open; component_cstr is a valid null-terminated C string.
        let new_fd = unsafe {
            libc::openat(
                cur_fd,
                component_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | nofollow_flag | libc::O_CLOEXEC,
            )
        };
        if new_fd >= 0 {
            // SAFETY: new_fd is valid.
            current_owned = unsafe { OwnedFd::from_raw_fd(new_fd) };
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            // SAFETY: cur_fd open; component_cstr valid.
            let ret = unsafe { libc::mkdirat(cur_fd, component_cstr.as_ptr(), 0o700) };
            if ret < 0 {
                let mkdir_err = std::io::Error::last_os_error();
                if mkdir_err.raw_os_error() != Some(libc::EEXIST) {
                    anyhow::bail!(
                        "sec-001: mkdirat failed for {:?}; error={mkdir_err}",
                        component_cstr
                    );
                }
            }
            // SAFETY: cur_fd open; component_cstr valid.
            let retry_fd = unsafe {
                libc::openat(
                    cur_fd,
                    component_cstr.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | nofollow_flag | libc::O_CLOEXEC,
                )
            };
            if retry_fd < 0 {
                anyhow::bail!(
                    "sec-001: openat retry failed for {:?}; error={}",
                    component_cstr,
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: retry_fd is valid.
            current_owned = unsafe { OwnedFd::from_raw_fd(retry_fd) };
        } else {
            anyhow::bail!(
                "sec-001: openat refused {:?}; error={err} (possible symlink escape)",
                component_cstr
            );
        }
    }
    Ok(current_owned)
}

pub(super) fn path_looks_like_directory_target(path: &str) -> bool {
    path.ends_with('/') || Path::new(path).is_dir()
}

fn spec_is_directory_target(
    spec: &ExpectedOutputSpec,
    filesystem: &dyn DiscoveryFilesystem,
) -> bool {
    if spec.target_path.ends_with('/') {
        return true;
    }
    let recorder = NoopDiscoveryOperationRecorder;
    filesystem
        .path_metadata_with_recorder(Path::new(&spec.target_path), &recorder)
        .is_some_and(|metadata| metadata.kind == DiscoveryPathKind::Directory)
}

#[derive(Clone)]
pub(super) struct DeclaredOutputDiscoverySettlement {
    pub(super) decisions: Vec<OutputDiscoveryDecision>,
    pub(super) accepted_payloads: HashMap<String, Vec<u8>>,
    pub(super) idempotency_key: Option<String>,
    pub(super) accepted_aggregate_bytes: u64,
    pub(super) aggregate_cap_hit: bool,
}

pub(super) fn stamp_carry_forward_report(
    settlement: &mut DeclaredOutputDiscoverySettlement,
    fields: &crate::run_carry_forward::readback::ReportFields,
    specs: &[domain::discovery::ExpectedOutputSpec],
) -> Result<()> {
    for decision in &mut settlement.decisions {
        if decision.output_name != "run_report"
            || !decision.is_accepted()
            || decision.output_role != domain::discovery::ExpectedOutputRole::Machine
        {
            continue;
        }
        let Some(reference) = &decision.accepted_payload_ref else {
            continue;
        };
        let Some(bytes) = settlement.accepted_payloads.get_mut(reference) else {
            continue;
        };
        let spec = specs
            .iter()
            .find(|spec| {
                spec.output_name == decision.output_name && spec.output_role == decision.output_role
            })
            .context("run report output budget missing")?;
        // Malformed provider output stays on its existing validation/repair path.
        let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            continue;
        };
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        let original_digest = sha256_digest(bytes);
        object.extend(
            serde_json::to_value(fields)?
                .as_object()
                .context("report fields")?
                .clone(),
        );
        let stamped = serde_json::to_vec(&value)?;
        anyhow::ensure!(
            stamped.len() as u64 <= spec.max_bytes,
            "carry-forward report exceeds output bound"
        );
        let aggregate = settlement
            .accepted_aggregate_bytes
            .saturating_sub(bytes.len() as u64)
            + stamped.len() as u64;
        anyhow::ensure!(
            aggregate <= spec.aggregate_acceptance_cap_bytes,
            "carry-forward report exceeds aggregate bound"
        );
        decision
            .diagnostics
            .insert("p039_original_report_sha256".into(), original_digest);
        decision.size_bytes = Some(stamped.len() as u64);
        decision.content_digest = Some(sha256_digest(&stamped));
        decision.accepted_bytes_sha256 = decision.content_digest.clone();
        decision.aggregate_bytes_after_acceptance = Some(aggregate);
        settlement.accepted_aggregate_bytes = aggregate;
        *bytes = stamped;
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct P090StagedRepairMaterialization {
    pub(super) rows: Vec<CodeWriterOutputSettlementRow>,
    pub(super) commits: Vec<P090StagedRepairCommit>,
}

#[derive(Clone)]
pub(super) struct P090StagedRepairCommit {
    pub(super) output_name: String,
    pub(super) staging_path: String,
    pub(super) canonical_path: String,
}

pub(super) fn build_declared_output_discovery_settlement(
    expected_outputs: &[ExpectedOutputSpec],
    discovered_artifacts: &[acp::DiscoveredArtifact],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
) -> DeclaredOutputDiscoverySettlement {
    let filesystem = StdDiscoveryFilesystem;
    build_declared_output_discovery_settlement_with_filesystem(
        expected_outputs,
        discovered_artifacts,
        pre_prompt_expected_outputs,
        &filesystem,
    )
}

pub(super) fn build_declared_output_discovery_settlement_with_filesystem(
    expected_outputs: &[ExpectedOutputSpec],
    discovered_artifacts: &[acp::DiscoveredArtifact],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> DeclaredOutputDiscoverySettlement {
    build_declared_output_discovery_settlement_with_generated_run_state(
        expected_outputs,
        discovered_artifacts,
        pre_prompt_expected_outputs,
        filesystem,
        None,
    )
}

struct OutputDiscoveryCandidate {
    reason: OutputDiscoveryReason,
    provenance: OutputDiscoveryProvenance,
    payload_ref: String,
    bytes: Vec<u8>,
    source_path: Option<String>,
    baseline_status: Option<ExpectedPathBaselineStatus>,
    source: OutputDiscoveryCandidateSource,
}

enum OutputDiscoveryCandidateSource {
    File(Option<acp::DiscoveredArtifactSourceKind>),
    Directory(PrePromptExpectedOutputMetadata),
}

pub(super) fn build_declared_output_discovery_settlement_with_generated_run_state(
    expected_outputs: &[ExpectedOutputSpec],
    discovered_artifacts: &[acp::DiscoveredArtifact],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
    generated_run_state: Option<&GeneratedRunStateOutput>,
) -> DeclaredOutputDiscoverySettlement {
    let mut decisions = Vec::with_capacity(expected_outputs.len());
    let mut accepted_payloads = HashMap::new();
    let mut accepted_aggregate_bytes = 0u64;
    let mut aggregate_cap_hit = false;

    for spec in expected_outputs {
        let candidate = if spec.source_generation_owner == SourceGenerationOwner::ControlPlane {
            let generated_run_state_bytes =
                if crate::contracts::is_control_plane_run_state_spec(spec) {
                    let Some(bytes) = generated_run_state
                        .filter(|output| output.target_path == spec.target_path)
                        .and_then(|output| output.bytes.as_ref().ok())
                    else {
                        let mut decision = rejected_output_decision(
                            spec,
                            OutputDiscoveryReason::ReadError,
                            Some(OutputDiscoveryProvenance::ControlPlaneGenerated),
                            Some(spec.target_path.clone()),
                            None,
                            None,
                            Some(spec.max_bytes),
                            None,
                            filesystem,
                        );
                        decision.diagnostics.insert(
                            "control_plane_rejection".to_string(),
                            "run_state_projection_unavailable_or_invalid".to_string(),
                        );
                        decisions.push(decision);
                        continue;
                    };
                    Some(bytes.as_slice())
                } else {
                    None
                };
            read_control_plane_generated_output(spec, filesystem, generated_run_state_bytes)
        } else if spec_is_directory_target(spec, filesystem) {
            read_changed_directory_output(spec, pre_prompt_expected_outputs, filesystem)
        } else {
            match read_agent_output(
                spec,
                discovered_artifacts,
                pre_prompt_expected_outputs,
                filesystem,
            ) {
                Ok(candidate) => candidate,
                Err(decision) => {
                    decisions.push(decision);
                    continue;
                }
            }
        };

        let Some(OutputDiscoveryCandidate {
            reason,
            provenance,
            payload_ref,
            bytes,
            source_path,
            baseline_status,
            source,
        }) = candidate
        else {
            decisions.push(
                stale_expected_output_decision(spec, pre_prompt_expected_outputs, filesystem)
                    .unwrap_or_else(|| missing_output_decision(spec)),
            );
            continue;
        };
        let (directory, source_kind) = match &source {
            OutputDiscoveryCandidateSource::Directory(metadata) => (Some(metadata), None),
            OutputDiscoveryCandidateSource::File(source_kind) => (None, *source_kind),
        };
        let payload_size = bytes.len() as u64;

        if directory.is_none() {
            if matches!(
                provenance,
                OutputDiscoveryProvenance::ExactPath
                    | OutputDiscoveryProvenance::DeclaredReusePolicy
            ) {
                if let Some((reason, baseline_status)) =
                    exact_path_rejection_for_spec(spec, source_path.as_deref(), filesystem)
                {
                    decisions.push(rejected_output_decision(
                        spec,
                        reason,
                        Some(provenance),
                        source_path,
                        Some(baseline_status),
                        Some(payload_size),
                        Some(spec.max_bytes),
                        None,
                        filesystem,
                    ));
                    continue;
                }
            }
            if payload_size > spec.max_bytes {
                decisions.push(rejected_output_decision(
                    spec,
                    oversized_reason_for_provenance(provenance, source_kind),
                    Some(provenance),
                    source_path,
                    baseline_status,
                    Some(payload_size),
                    Some(spec.max_bytes),
                    (provenance == OutputDiscoveryProvenance::ControlPlaneGenerated)
                        .then_some(accepted_aggregate_bytes),
                    filesystem,
                ));
                continue;
            }
        }

        let aggregate_after = accepted_aggregate_bytes.saturating_add(payload_size);
        if aggregate_after > spec.aggregate_acceptance_cap_bytes {
            aggregate_cap_hit = true;
            decisions.push(rejected_output_decision(
                spec,
                OutputDiscoveryReason::AggregateExactOutputCap,
                Some(provenance),
                source_path,
                baseline_status,
                Some(payload_size),
                Some(spec.max_bytes),
                Some(accepted_aggregate_bytes),
                filesystem,
            ));
            continue;
        }

        accepted_aggregate_bytes = aggregate_after;
        let digest = sha256_digest(&bytes);
        accepted_payloads.insert(payload_ref.clone(), bytes);
        let mut diagnostics = BTreeMap::new();
        if let Some(metadata) = directory {
            diagnostics.insert("output_kind".to_string(), "directory_manifest".to_string());
            if let Some(file_count) = metadata.file_count {
                diagnostics.insert("file_count".to_string(), file_count.to_string());
            }
            if let Some(total_bytes) = metadata.size_bytes {
                diagnostics.insert("directory_total_bytes".to_string(), total_bytes.to_string());
            }
        } else if let Some(source_kind) = source_kind {
            diagnostics.insert("source_kind".to_string(), enum_snake_value(source_kind));
            if source_kind == acp::DiscoveredArtifactSourceKind::ChainworksOutput
                && matches!(
                    provenance,
                    OutputDiscoveryProvenance::ExactPath
                        | OutputDiscoveryProvenance::DeclaredReusePolicy
                )
            {
                diagnostics.insert("output_mode".to_string(), "direct_file_ref".to_string());
            }
        }
        decisions.push(OutputDiscoveryDecision {
            output_name: spec.output_name.clone(),
            output_role: spec.output_role,
            target_path: spec.target_path.clone(),
            companion_of: spec.companion_of.clone(),
            status: OutputDiscoveryStatus::Accepted,
            reason,
            provenance: Some(provenance),
            canonical_path: directory
                .and_then(|metadata| metadata.canonical_path.clone())
                .or_else(|| {
                    canonical_path_for_decision(
                        source_path.as_deref(),
                        &spec.target_path,
                        filesystem,
                    )
                }),
            root_class: directory
                .map(|metadata| metadata.root_class)
                .or_else(|| spec.authorized_roots.first().map(|root| root.root_class)),
            baseline_status,
            size_bytes: Some(
                directory
                    .and_then(|metadata| metadata.size_bytes)
                    .unwrap_or(payload_size),
            ),
            content_digest: match directory {
                Some(metadata) => metadata.content_digest.clone(),
                None => Some(digest.clone()),
            },
            max_bytes_applied: Some(spec.max_bytes),
            aggregate_bytes_after_acceptance: Some(aggregate_after),
            accepted_payload_ref: Some(payload_ref),
            accepted_bytes_sha256: Some(digest),
            generated_by: (spec.source_generation_owner == SourceGenerationOwner::ControlPlane)
                .then_some("control_plane".to_string()),
            diagnostics,
            decision_at: chrono::Utc::now(),
        });
    }

    DeclaredOutputDiscoverySettlement {
        decisions,
        accepted_payloads,
        idempotency_key: discovery_settlement_idempotency_key(pre_prompt_expected_outputs),
        accepted_aggregate_bytes,
        aggregate_cap_hit,
    }
}

fn read_agent_output(
    spec: &ExpectedOutputSpec,
    discovered_artifacts: &[acp::DiscoveredArtifact],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> Result<Option<OutputDiscoveryCandidate>, OutputDiscoveryDecision> {
    if let Some(artifact) = find_provider_envelope_for_spec(discovered_artifacts, spec) {
        if looks_like_direct_file_ref_manifest(&artifact.content) {
            let candidate = read_direct_file_ref_output(
                spec,
                artifact,
                pre_prompt_expected_outputs,
                filesystem,
            )
            .map_err(|rejection| {
                let mut decision = rejected_output_decision(
                    spec,
                    OutputDiscoveryReason::ContractInvalid,
                    Some(OutputDiscoveryProvenance::ProviderEnvelope),
                    None,
                    None,
                    Some(artifact.content.len() as u64),
                    Some(spec.max_bytes),
                    None,
                    filesystem,
                );
                decision
                    .diagnostics
                    .insert("output_mode".to_string(), "direct_file_ref".to_string());
                decision.diagnostics.insert(
                    "direct_file_ref_rejection".to_string(),
                    rejection.to_string(),
                );
                decision
            })?;
            return Ok(Some(candidate));
        }
        return Ok(Some(OutputDiscoveryCandidate {
            reason: OutputDiscoveryReason::ProviderEnvelope,
            provenance: OutputDiscoveryProvenance::ProviderEnvelope,
            payload_ref: provider_envelope_payload_ref(&spec.output_name),
            bytes: artifact.content.clone(),
            source_path: None,
            baseline_status: None,
            source: OutputDiscoveryCandidateSource::File(Some(artifact.source_kind)),
        }));
    }
    if let Some(artifact) = find_exact_path_artifact_for_spec(discovered_artifacts, spec) {
        return Ok(Some(OutputDiscoveryCandidate {
            reason: OutputDiscoveryReason::ExactPathChanged,
            provenance: OutputDiscoveryProvenance::ExactPath,
            payload_ref: exact_path_payload_ref(&spec.output_name),
            bytes: artifact.content.clone(),
            source_path: artifact.source_path.clone(),
            baseline_status: Some(ExpectedPathBaselineStatus::RegularContentCaptured),
            source: OutputDiscoveryCandidateSource::File(Some(artifact.source_kind)),
        }));
    }
    Ok(
        (spec.reuse_policy == OutputReusePolicy::AllowUnchangedExisting)
            .then(|| {
                read_declared_reuse_policy_output(spec, pre_prompt_expected_outputs, filesystem)
            })
            .flatten(),
    )
}

fn discovery_settlement_idempotency_key(
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
) -> Option<String> {
    pre_prompt_expected_outputs.first().map(|metadata| {
        format!(
            "{}:{}",
            metadata.agent_execution_id, metadata.discovery_generation_id
        )
    })
}

pub(super) fn settle_agent_outputs_from_discovery_decisions(
    _declared_outputs: &[DeclaredOutput],
    expected_outputs: &[ExpectedOutputSpec],
    discovered_artifacts: &[acp::DiscoveredArtifact],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
) -> Result<DeclaredOutputDiscoverySettlement> {
    Ok(build_declared_output_discovery_settlement(
        expected_outputs,
        discovered_artifacts,
        pre_prompt_expected_outputs,
    ))
}

pub(super) fn enforce_changed_files_manifest_evidence_status(
    summary: &mut TaskValidationSummary,
    manifest_status: Option<&GitManifestStatus>,
) {
    let Some(manifest_status) = manifest_status else {
        return;
    };
    if matches!(
        manifest_status,
        GitManifestStatus::Available | GitManifestStatus::NotDeclared
    ) {
        return;
    }

    let status_label = match manifest_status {
        GitManifestStatus::Available => "available",
        GitManifestStatus::Timeout => "timeout",
        GitManifestStatus::NotGitRepository => "not_git_repository",
        GitManifestStatus::CommandFailed => "command_failed",
        GitManifestStatus::NotDeclared => "not_declared",
    };
    let message = format!(
        "evidence_incomplete: control-plane changed_files_manifest status is {status_label}"
    );
    summary.failure_class = Some(domain::validation::ValidationFailureClass::PersistenceFailure);
    summary.failure_summary = Some(message.clone());

    if let Some(result) = summary
        .output_results
        .iter_mut()
        .find(|result| result.output_name == "changed_files_manifest")
    {
        result.status = domain::validation::ValidationStatus::Failed;
        result.validation_error = Some(message);
    } else {
        summary
            .output_results
            .push(domain::validation::OutputValidationResult {
                output_name: "changed_files_manifest".to_string(),
                contract_id: Some("changed_files_manifest".to_string()),
                status: domain::validation::ValidationStatus::Failed,
                missing_fields: Vec::new(),
                validation_error: Some(message),
                raw_payload_size: 0,
            });
    }
}

pub(super) fn generated_run_state_failed(settlement: &DeclaredOutputDiscoverySettlement) -> bool {
    settlement.decisions.iter().any(|decision| {
        decision.output_name == "run_state"
            && decision.generated_by.as_deref() == Some("control_plane")
            && !decision.is_accepted()
    })
}

pub(super) fn enforce_generated_run_state_status(
    summary: &mut TaskValidationSummary,
    settlement: &DeclaredOutputDiscoverySettlement,
) {
    for result in &mut summary.output_results {
        if result.output_name == "run_state"
            && result.status == domain::validation::ValidationStatus::NoContractDeclared
            && settlement.decisions.iter().any(|decision| {
                decision.output_name == result.output_name
                    && decision.generated_by.as_deref() == Some("control_plane")
                    && decision.is_accepted()
            })
        {
            // Legacy schema-less declarations are validated by the DB projection
            // identity check. Do not include them in provider repair allowlists.
            result.status = domain::validation::ValidationStatus::Passed;
        }
    }
    if generated_run_state_failed(settlement) {
        summary.failure_class =
            Some(domain::validation::ValidationFailureClass::PersistenceFailure);
        summary.failure_summary = Some(
            "control_plane_run_state_unavailable: inspect projection generation, export safety and output limits; provider repair cannot regenerate this output".to_string(),
        );
    }
}

pub(super) fn materialize_validated_discovery_decisions(
    declared_outputs: &[DeclaredOutput],
    settlement: &DeclaredOutputDiscoverySettlement,
    validation: &TaskValidationSummary,
    trusted_output_root: Option<&Path>,
) -> Result<()> {
    let valid_output_names: HashSet<&str> = validation
        .output_results
        .iter()
        .filter(|result| {
            result.status == domain::validation::ValidationStatus::Passed
                || result.status == domain::validation::ValidationStatus::NoContractDeclared
        })
        .map(|result| result.output_name.as_str())
        .collect();

    for declared in declared_outputs {
        materialize_validated_output_candidate(
            &declared.output_name,
            &declared.output_name,
            &declared.target_path,
            settlement,
            &valid_output_names,
            trusted_output_root,
        )?;

        if let (Some(companion_name), Some(companion_path)) = (
            declared.companion_output_name.as_deref(),
            declared.companion_path.as_deref(),
        ) {
            materialize_validated_output_candidate(
                companion_name,
                &declared.output_name,
                companion_path,
                settlement,
                &valid_output_names,
                trusted_output_root,
            )?;
        }
    }
    Ok(())
}

fn materialize_validated_output_candidate(
    output_name: &str,
    validation_gate_output_name: &str,
    target_path: &str,
    settlement: &DeclaredOutputDiscoverySettlement,
    valid_output_names: &HashSet<&str>,
    trusted_output_root: Option<&Path>,
) -> Result<()> {
    if path_looks_like_directory_target(target_path) {
        return Ok(());
    }
    if !valid_output_names.contains(validation_gate_output_name) {
        return Ok(());
    }
    let Some(decision) = settlement
        .decisions
        .iter()
        .find(|decision| decision.output_name == output_name)
    else {
        return Ok(());
    };
    if decision.status != OutputDiscoveryStatus::Accepted {
        return Ok(());
    }
    if decision.reason == OutputDiscoveryReason::ControlPlaneGenerated {
        return Ok(());
    }
    let Some(payload_ref) = decision.accepted_payload_ref.as_ref() else {
        anyhow::bail!(
            "accepted decision for '{}' has no payload_ref; cannot materialize",
            output_name
        );
    };
    let Some(bytes) = settlement.accepted_payloads.get(payload_ref) else {
        anyhow::bail!(
            "accepted decision for '{}' references payload '{}' but bytes are missing; cannot materialize",
            output_name, payload_ref
        );
    };
    write_discovered_output(target_path, bytes, trusted_output_root)
}

pub(super) fn merge_repair_captured_outputs(
    original: &[CapturedOutput],
    repair: &[CapturedOutput],
) -> Vec<CapturedOutput> {
    original
        .iter()
        .map(|original_output| {
            let repair_output = repair.iter().find(|candidate| {
                candidate.declared.output_name == original_output.declared.output_name
            });
            CapturedOutput {
                declared: original_output.declared.clone(),
                machine_bytes: repair_output
                    .and_then(|output| output.machine_bytes.clone())
                    .or_else(|| original_output.machine_bytes.clone()),
                companion_bytes: repair_output
                    .and_then(|output| output.companion_bytes.clone())
                    .or_else(|| original_output.companion_bytes.clone()),
            }
        })
        .collect()
}

pub(super) fn merge_repair_discovery_settlements(
    original: &DeclaredOutputDiscoverySettlement,
    repair: &DeclaredOutputDiscoverySettlement,
) -> DeclaredOutputDiscoverySettlement {
    let mut decisions = original.decisions.clone();
    for repair_decision in &repair.decisions {
        if let Some(existing) = decisions.iter_mut().find(|decision| {
            decision.output_name == repair_decision.output_name
                && decision.output_role == repair_decision.output_role
        }) {
            *existing = repair_decision.clone();
        } else {
            decisions.push(repair_decision.clone());
        }
    }

    let mut accepted_payloads = original.accepted_payloads.clone();
    accepted_payloads.extend(repair.accepted_payloads.clone());

    DeclaredOutputDiscoverySettlement {
        decisions,
        accepted_aggregate_bytes: accepted_payloads
            .values()
            .map(|bytes| bytes.len() as u64)
            .sum(),
        accepted_payloads,
        idempotency_key: repair
            .idempotency_key
            .clone()
            .or_else(|| original.idempotency_key.clone()),
        aggregate_cap_hit: original.aggregate_cap_hit || repair.aggregate_cap_hit,
    }
}

pub(super) fn stage_p090_repair_materialization(
    artifact_root: &str,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_execution_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
    repair_attempt: i64,
    receipt_id: &str,
    declared_outputs: &[DeclaredOutput],
    settlement: &DeclaredOutputDiscoverySettlement,
    validation: &TaskValidationSummary,
    created_at: chrono::DateTime<chrono::Utc>,
) -> Result<P090StagedRepairMaterialization> {
    let mut commits = Vec::new();
    let rows = settlement
        .decisions
        .iter()
        .map(|decision| {
            let validation_result = validation
                .output_results
                .iter()
                .find(|result| result.output_name == decision.output_name);
            let valid = validation_result.is_none_or(|result| {
                result.status == domain::validation::ValidationStatus::Passed
                    || result.status == domain::validation::ValidationStatus::NoContractDeclared
            });
            let payload = decision
                .accepted_payload_ref
                .as_ref()
                .and_then(|payload_ref| settlement.accepted_payloads.get(payload_ref));
            let candidate_digest = payload.map(|bytes| sha256_digest(bytes));
            let canonical_path = declared_outputs
                .iter()
                .find_map(|declared| {
                    if declared.output_name == decision.output_name {
                        Some(declared.target_path.clone())
                    } else if declared.companion_output_name.as_deref()
                        == Some(decision.output_name.as_str())
                    {
                        declared.companion_path.clone()
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    decision
                        .canonical_path
                        .clone()
                        .unwrap_or_else(|| decision.target_path.clone())
                });
            let generated_projection = decision.output_name == "run_state"
                && decision.generated_by.as_deref() == Some("control_plane");
            let canonical_before_sha256 = if generated_projection {
                None
            } else {
                file_sha256_if_exists(&canonical_path)?
            };
            let output_is_directory = decision
                .diagnostics
                .get("output_kind")
                .is_some_and(|kind| kind == "directory_manifest")
                || path_looks_like_directory_target(&canonical_path);
            let staging_path = if let Some(bytes) =
                payload.filter(|_| !output_is_directory && !generated_projection)
            {
                let path = p090_repair_staging_path(
                    artifact_root,
                    agent_execution_id,
                    repair_attempt,
                    &decision.output_name,
                );
                write_discovered_output(&path, bytes, Some(Path::new(artifact_root)))?;
                Some(path)
            } else {
                None
            };
            let materializes = decision.status == OutputDiscoveryStatus::Accepted
                && valid
                && staging_path.is_some();
            if materializes {
                commits.push(P090StagedRepairCommit {
                    output_name: decision.output_name.clone(),
                    staging_path: staging_path.clone().expect("checked above"),
                    canonical_path: canonical_path.clone(),
                });
            }
            Ok(CodeWriterOutputSettlementRow {
                id: format!("{receipt_id}:{}", decision.output_name),
                receipt_id: receipt_id.to_string(),
                run_id,
                stage_id: stage_id.to_string(),
                stage_execution_id,
                agent_execution_id,
                session_generation_id: Some(
                    session_generation_id
                        .map(str::to_string)
                        .unwrap_or_else(|| "none".to_string()),
                ),
                repair_attempt,
                output_name: decision.output_name.clone(),
                contract_id: validation_result
                    .and_then(|result| result.contract_id.clone())
                    .unwrap_or_else(|| decision.output_name.clone()),
                source_kind: p090_settlement_source_kind(decision, true),
                source_generation_owner: decision
                    .generated_by
                    .as_deref()
                    .map(|_| "control_plane")
                    .unwrap_or("agent")
                    .to_string(),
                candidate_digest: candidate_digest.clone(),
                staging_path,
                canonical_path,
                canonical_before_sha256,
                canonical_after_sha256: None,
                decision: p090_settlement_decision(decision, valid).to_string(),
                rejection_reason: p090_settlement_rejection_reason(decision, validation_result),
                materialization_state: if materializes {
                    "staged".to_string()
                } else {
                    "not_materialized".to_string()
                },
                active_pointer_generation_id: materializes.then(|| {
                    format!(
                        "{agent_execution_id}:{}:{}",
                        repair_attempt, decision.output_name
                    )
                }),
                created_at,
                committed_at: None,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(P090StagedRepairMaterialization { rows, commits })
}

pub(super) fn commit_p090_staged_repair_materialization(
    staged: P090StagedRepairMaterialization,
    committed_at: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<CodeWriterOutputSettlementRow>> {
    let mut committed_after_sha256 = HashMap::new();
    for commit in &staged.commits {
        let bytes = std::fs::read(&commit.staging_path).with_context(|| {
            format!(
                "read staged P090 repair output {} for {}",
                commit.staging_path, commit.output_name
            )
        })?;
        write_discovered_output(&commit.canonical_path, &bytes, None).with_context(|| {
            format!(
                "commit staged P090 repair output {} to {}",
                commit.output_name, commit.canonical_path
            )
        })?;
        committed_after_sha256.insert(commit.output_name.clone(), sha256_digest(&bytes));
    }
    let mut rows = staged.rows;
    for row in &mut rows {
        if let Some(after_sha256) = committed_after_sha256.get(row.output_name.as_str()) {
            row.materialization_state = "committed".to_string();
            row.canonical_after_sha256 = Some(after_sha256.clone());
            row.committed_at = Some(committed_at);
        }
    }
    Ok(rows)
}

pub(super) async fn publish_p090_committed_repair_artifact_generations(
    pool: &SqlitePool,
    rows: &[CodeWriterOutputSettlementRow],
) -> Result<()> {
    for row in rows {
        if row.decision != "accepted" || row.materialization_state != "committed" {
            continue;
        }
        if row.canonical_after_sha256.is_none() || !known_contract_id(&row.contract_id) {
            continue;
        }
        let raw_status = extract_contract_status_from_file(&row.contract_id, &row.canonical_path)
            .ok()
            .flatten()
            .unwrap_or_else(|| "unknown".to_string());
        artifact_contracts::upsert_generation_and_rebuild(
            pool,
            ActiveArtifactGenerationInput {
                run_id: row.run_id,
                artifact_id: domain::ids::ArtifactId::new(),
                contract_id: row.contract_id.clone(),
                canonical_path: row.output_name.clone(),
                raw_path: row.canonical_path.clone(),
                raw_status,
                generation_id: row
                    .active_pointer_generation_id
                    .clone()
                    .unwrap_or_else(|| row.id.clone()),
                source_agent_execution_id: Some(row.agent_execution_id.to_string()),
                source_stage_execution_id: Some(row.stage_execution_id.to_string()),
                source_session_generation_id: row.session_generation_id.clone(),
                source_work_item_id: None,
                supersedes_generation_id: None,
                output_settlement: AgentOutputSettlement::ValidOutputsFromFailedExecution,
                partial: true,
                warnings: vec![
                    "P090 accepted staged repair settlement row published this active generation"
                        .to_string(),
                ],
            },
        )
        .await?;
    }
    Ok(())
}

fn p090_repair_staging_path(
    artifact_root: &str,
    agent_execution_id: domain::ids::AgentExecutionId,
    repair_attempt: i64,
    output_name: &str,
) -> String {
    Path::new(artifact_root)
        .join("repair-staging")
        .join(agent_execution_id.to_string())
        .join(repair_attempt.to_string())
        .join(p090_safe_staging_filename(output_name))
        .to_string_lossy()
        .into_owned()
}

fn p090_safe_staging_filename(output_name: &str) -> String {
    output_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn file_sha256_if_exists(path: &str) -> Result<Option<String>> {
    let path = Path::new(path);
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(sha256_digest(&std::fs::read(path)?)))
}

pub(super) fn declared_artifact_digest(path: &Path) -> Result<(String, i64)> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let before = file.metadata()?;
    anyhow::ensure!(before.is_file(), "declared output is not a regular file");
    let size = i64::try_from(before.len()).context("declared output exceeds metadata size")?;
    let mut reader = (&file).take(before.len().saturating_add(1));
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut read = 0_u64;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        read += count as u64;
        digest.update(&buffer[..count]);
    }
    let identity = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    anyhow::ensure!(
        read == before.len()
            && identity(&before) == identity(&file.metadata()?)
            && identity(&before) == identity(&std::fs::symlink_metadata(path)?),
        "declared output changed while hashing"
    );
    Ok((format!("{:x}", digest.finalize()), size))
}

fn exact_path_rejection_for_spec(
    spec: &ExpectedOutputSpec,
    source_path: Option<&str>,
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<(OutputDiscoveryReason, ExpectedPathBaselineStatus)> {
    let source_path = source_path?;
    let source = Path::new(source_path);
    let recorder = NoopDiscoveryOperationRecorder;
    let source_metadata = match filesystem.path_metadata_with_recorder(source, &recorder) {
        Some(metadata) => metadata,
        None => {
            return Some((
                OutputDiscoveryReason::ReadError,
                ExpectedPathBaselineStatus::Unreadable,
            ));
        }
    };
    let source_is_symlink = source_metadata.kind == DiscoveryPathKind::Symlink;
    let canonical_source = match filesystem.canonicalize_path_with_recorder(source, &recorder) {
        Some(path) => path,
        None => {
            return Some((
                OutputDiscoveryReason::ReadError,
                ExpectedPathBaselineStatus::Unreadable,
            ));
        }
    };
    if filesystem
        .path_metadata_with_recorder(&canonical_source, &recorder)
        .is_none_or(|metadata| metadata.kind != DiscoveryPathKind::RegularFile)
    {
        return Some((
            OutputDiscoveryReason::NotRegularFile,
            ExpectedPathBaselineStatus::NotRegularFile,
        ));
    }

    if authorized_root_class_for_canonical_path(spec, &canonical_source, filesystem).is_some() {
        return None;
    }

    if source_is_symlink {
        return Some((
            OutputDiscoveryReason::SymlinkEscape,
            ExpectedPathBaselineStatus::SymlinkEscape,
        ));
    }

    if spec
        .authorized_roots
        .iter()
        .any(|root| root.root_class == OutputRootClass::ChainworksMetaRoot)
        && path_mentions_chainworks_run(&canonical_source)
    {
        return Some((
            OutputDiscoveryReason::WrongRunMetaRoot,
            ExpectedPathBaselineStatus::UnauthorizedRoot,
        ));
    }

    Some((
        OutputDiscoveryReason::UnauthorizedRoot,
        ExpectedPathBaselineStatus::UnauthorizedRoot,
    ))
}

fn authorized_root_class_for_canonical_path(
    spec: &ExpectedOutputSpec,
    canonical_path: &Path,
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<OutputRootClass> {
    let recorder = NoopDiscoveryOperationRecorder;
    spec.authorized_roots.iter().find_map(|root| {
        let root_path = Path::new(&root.root_path);
        let canonical_root = filesystem
            .canonicalize_path_with_recorder(root_path, &recorder)
            .unwrap_or_else(|| {
                if root_path.is_absolute() {
                    root_path.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map(|cwd| cwd.join(root_path))
                        .unwrap_or_else(|_| root_path.to_path_buf())
                }
            });
        canonical_path
            .starts_with(&canonical_root)
            .then_some(root.root_class)
    })
}

fn path_mentions_chainworks_run(path: &Path) -> bool {
    let components: Vec<_> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    components
        .windows(2)
        .any(|window| window == [".chainworks", "runs"])
}

pub(super) fn declared_output_has_accepted_discovery_decision(
    decisions: Option<&[OutputDiscoveryDecision]>,
    output_name: &str,
    output_role: domain::discovery::ExpectedOutputRole,
) -> bool {
    decisions.map_or(true, |decisions| {
        decisions.iter().any(|decision| {
            decision.output_name == output_name
                && decision.output_role == output_role
                && decision.status == OutputDiscoveryStatus::Accepted
        })
    })
}

fn find_provider_envelope_for_spec<'a>(
    discovered_artifacts: &'a [acp::DiscoveredArtifact],
    spec: &ExpectedOutputSpec,
) -> Option<&'a acp::DiscoveredArtifact> {
    discovered_artifacts.iter().find(|artifact| {
        artifact.source_path.is_none()
            && matches!(
                artifact.source_kind,
                acp::DiscoveredArtifactSourceKind::ProviderEnvelope
                    | acp::DiscoveredArtifactSourceKind::ChainworksOutput
            )
            && (artifact.name == spec.output_name || artifact.name == spec.target_path)
    })
}

fn find_exact_path_artifact_for_spec<'a>(
    discovered_artifacts: &'a [acp::DiscoveredArtifact],
    spec: &ExpectedOutputSpec,
) -> Option<&'a acp::DiscoveredArtifact> {
    discovered_artifacts.iter().find(|artifact| {
        artifact
            .source_path
            .as_deref()
            .is_some_and(|source_path| source_path == spec.target_path)
    })
}

fn read_control_plane_generated_output(
    spec: &ExpectedOutputSpec,
    filesystem: &dyn DiscoveryFilesystem,
    generated_run_state_bytes: Option<&[u8]>,
) -> Option<OutputDiscoveryCandidate> {
    let recorder = NoopDiscoveryOperationRecorder;
    let bytes = if crate::contracts::is_control_plane_run_state_spec(spec) {
        generated_run_state_bytes?.to_vec()
    } else {
        filesystem.read_file_with_cap_and_recorder(
            Path::new(&spec.target_path),
            spec.max_bytes,
            &recorder,
        )?
    };
    Some(OutputDiscoveryCandidate {
        reason: OutputDiscoveryReason::ControlPlaneGenerated,
        provenance: OutputDiscoveryProvenance::ControlPlaneGenerated,
        payload_ref: control_plane_payload_ref(&spec.output_name),
        bytes,
        source_path: Some(spec.target_path.clone()),
        baseline_status: Some(ExpectedPathBaselineStatus::RegularContentCaptured),
        source: OutputDiscoveryCandidateSource::File(None),
    })
}

fn read_direct_file_ref_output(
    spec: &ExpectedOutputSpec,
    artifact: &acp::DiscoveredArtifact,
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> Result<OutputDiscoveryCandidate, &'static str> {
    let manifest = direct_file_ref_manifest(&artifact.content, &spec.output_name)
        .ok_or("invalid_manifest_or_output_identity")?;
    if manifest.path != spec.target_path {
        return Err("manifest_path_differs_from_declared_target");
    }
    if let Some((reason, _)) = exact_path_rejection_for_spec(spec, Some(&manifest.path), filesystem)
    {
        return Err(match reason {
            OutputDiscoveryReason::UnauthorizedRoot => "canonical_file_unauthorized_root",
            OutputDiscoveryReason::WrongRunMetaRoot => "canonical_file_wrong_run_meta_root",
            OutputDiscoveryReason::SymlinkEscape => "canonical_file_symlink_escape",
            OutputDiscoveryReason::NotRegularFile => "canonical_file_not_regular",
            _ => "canonical_file_unreadable",
        });
    }

    let recorder = NoopDiscoveryOperationRecorder;
    let bytes = filesystem
        .read_file_with_cap_and_recorder(
            Path::new(&manifest.path),
            spec.max_bytes.saturating_add(1),
            &recorder,
        )
        .ok_or("canonical_file_read_failed")?;
    if bytes.len() as u64 > spec.max_bytes {
        return Err("canonical_file_exceeds_output_limit");
    }

    let digest = sha256_digest(&bytes);
    let digest_is_placeholder = manifest
        .digest
        .as_deref()
        .is_some_and(direct_file_ref_placeholder_digest);
    if manifest.digest.as_deref().is_some_and(|expected| {
        !direct_file_ref_placeholder_digest(expected) && normalize_sha256_digest(expected) != digest
    }) {
        return Err("manifest_digest_differs_from_canonical_file");
    }
    if manifest.size_bytes.is_some_and(|expected| {
        !direct_file_ref_placeholder_size(expected, bytes.len(), digest_is_placeholder)
            && expected != bytes.len() as u64
    }) {
        return Err("manifest_size_differs_from_canonical_file");
    }

    let previous = pre_prompt_expected_outputs
        .iter()
        .find(|metadata| {
            metadata.output_name == spec.output_name && metadata.target_path == spec.target_path
        })
        .ok_or("pre_prompt_baseline_missing")?;
    let reason = match previous.baseline_status {
        ExpectedPathBaselineStatus::Absent => OutputDiscoveryReason::ExactPathNew,
        ExpectedPathBaselineStatus::RegularContentCaptured => {
            if previous.content_digest.as_deref() == Some(digest.as_str()) {
                if spec.reuse_policy == OutputReusePolicy::AllowUnchangedExisting {
                    OutputDiscoveryReason::DeclaredReusePolicy
                } else {
                    return Err("canonical_file_unchanged_from_pre_prompt_baseline");
                }
            } else {
                OutputDiscoveryReason::ExactPathChanged
            }
        }
        _ => OutputDiscoveryReason::ExactPathChanged,
    };

    let (provenance, payload_ref) = if reason == OutputDiscoveryReason::DeclaredReusePolicy {
        (
            OutputDiscoveryProvenance::DeclaredReusePolicy,
            declared_reuse_policy_payload_ref(&spec.output_name),
        )
    } else {
        (
            OutputDiscoveryProvenance::ExactPath,
            exact_path_payload_ref(&spec.output_name),
        )
    };
    Ok(OutputDiscoveryCandidate {
        reason,
        provenance,
        payload_ref,
        bytes,
        source_path: Some(manifest.path),
        baseline_status: Some(previous.baseline_status),
        source: OutputDiscoveryCandidateSource::File(Some(artifact.source_kind)),
    })
}

struct DirectFileRefManifest {
    path: String,
    digest: Option<String>,
    size_bytes: Option<u64>,
}

fn looks_like_direct_file_ref_manifest(content: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(content) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    let mode = object
        .get("mode")
        .or_else(|| object.get("output_mode"))
        .or_else(|| object.get("content_mode"))
        .and_then(serde_json::Value::as_str);
    if matches!(
        mode,
        Some("direct_file" | "direct_file_ref" | "file_ref" | "canonical_file")
    ) {
        return true;
    }
    (object.contains_key("path") || object.contains_key("canonical_path"))
        && (object.contains_key("digest")
            || object.contains_key("sha256")
            || object.contains_key("size_bytes")
            || object.contains_key("bytes")
            || object.contains_key("output_name"))
}

fn direct_file_ref_manifest(content: &[u8], output_name: &str) -> Option<DirectFileRefManifest> {
    let value = serde_json::from_slice::<serde_json::Value>(content).ok()?;
    let object = value.as_object()?;
    let mode = object
        .get("mode")
        .or_else(|| object.get("output_mode"))
        .or_else(|| object.get("content_mode"))
        .and_then(serde_json::Value::as_str);
    if let Some(mode) = mode {
        if !matches!(
            mode,
            "direct_file" | "direct_file_ref" | "file_ref" | "canonical_file"
        ) {
            return None;
        }
    }
    let actual_output_name = object
        .get("output_name")
        .and_then(serde_json::Value::as_str);
    if actual_output_name.is_some_and(|actual| actual != output_name) {
        return None;
    }
    let path = object
        .get("path")
        .or_else(|| object.get("canonical_path"))
        .and_then(serde_json::Value::as_str)?
        .trim();
    if path.is_empty() {
        return None;
    }
    let digest = object
        .get("digest")
        .or_else(|| object.get("sha256"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let size_bytes = object
        .get("size_bytes")
        .or_else(|| object.get("bytes"))
        .and_then(serde_json::Value::as_u64);
    if mode.is_none()
        && (actual_output_name != Some(output_name) || digest.is_none() || size_bytes.is_none())
    {
        return None;
    }
    Some(DirectFileRefManifest {
        path: path.to_string(),
        digest,
        size_bytes,
    })
}

fn direct_file_ref_placeholder_digest(value: &str) -> bool {
    let trimmed = value.trim().trim_start_matches("sha256:").trim();
    trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "pending" | "tbd" | "unknown" | "placeholder"
        )
        || trimmed.len() != 64
        || !trimmed.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn direct_file_ref_placeholder_size(
    expected: u64,
    actual: usize,
    digest_is_placeholder: bool,
) -> bool {
    if expected == 0 && actual > 0 {
        return true;
    }
    digest_is_placeholder && expected != actual as u64
}

fn normalize_sha256_digest(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.starts_with("sha256:") {
        trimmed.to_string()
    } else {
        format!("sha256:{trimmed}")
    }
}

fn read_declared_reuse_policy_output(
    spec: &ExpectedOutputSpec,
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<OutputDiscoveryCandidate> {
    let metadata = pre_prompt_expected_outputs.iter().find(|metadata| {
        metadata.output_name == spec.output_name
            && metadata.target_path == spec.target_path
            && metadata.baseline_status == ExpectedPathBaselineStatus::RegularContentCaptured
    })?;
    let pre_prompt_digest = metadata.content_digest.as_deref()?;
    if exact_path_rejection_for_spec(spec, Some(&spec.target_path), filesystem).is_some() {
        return None;
    }
    let recorder = NoopDiscoveryOperationRecorder;
    let bytes = filesystem.read_file_with_cap_and_recorder(
        Path::new(&spec.target_path),
        spec.max_bytes,
        &recorder,
    )?;
    if sha256_digest(&bytes) != pre_prompt_digest {
        return None;
    }
    Some(OutputDiscoveryCandidate {
        reason: OutputDiscoveryReason::DeclaredReusePolicy,
        provenance: OutputDiscoveryProvenance::DeclaredReusePolicy,
        payload_ref: declared_reuse_policy_payload_ref(&spec.output_name),
        bytes,
        source_path: Some(spec.target_path.clone()),
        baseline_status: Some(metadata.baseline_status),
        source: OutputDiscoveryCandidateSource::File(None),
    })
}

fn read_changed_directory_output(
    spec: &ExpectedOutputSpec,
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<OutputDiscoveryCandidate> {
    let current = filesystem.capture_pre_prompt_expected_output_metadata_with_recorder(
        spec,
        &PrePromptExpectedOutputContext {
            agent_execution_id: "directory-output-settlement".to_string(),
            stage_execution_id: "directory-output-settlement".to_string(),
            attempt_number: 0,
            session_generation_id: "directory-output-settlement".to_string(),
            prompt_turn_id: "directory-output-settlement".to_string(),
            discovery_generation_id: "directory-output-settlement".to_string(),
        },
        &NoopDiscoveryOperationRecorder,
    );
    if current.baseline_status != ExpectedPathBaselineStatus::DirectoryManifestCaptured {
        return None;
    }
    if current.file_count.unwrap_or(0) == 0 {
        return None;
    }

    let previous = pre_prompt_expected_outputs.iter().find(|metadata| {
        metadata.output_name == spec.output_name && metadata.target_path == spec.target_path
    });
    let reason = match previous {
        Some(metadata)
            if metadata.baseline_status
                == ExpectedPathBaselineStatus::DirectoryManifestCaptured =>
        {
            if metadata.content_digest == current.content_digest {
                return None;
            }
            OutputDiscoveryReason::ExactPathChanged
        }
        Some(metadata) if metadata.baseline_status == ExpectedPathBaselineStatus::Absent => {
            OutputDiscoveryReason::ExactPathNew
        }
        Some(metadata)
            if metadata.file_type == "directory"
                && metadata.mtime_ns.is_some()
                && metadata.mtime_ns != current.mtime_ns =>
        {
            OutputDiscoveryReason::ExactPathChanged
        }
        Some(_) | None => OutputDiscoveryReason::ExactPathChanged,
    };

    let payload = serde_json::json!({
        "schema_version": "directory_manifest_v1",
        "output_name": spec.output_name,
        "target_path": spec.target_path,
        "canonical_path": current.canonical_path.clone(),
        "file_count": current.file_count,
        "total_bytes": current.size_bytes,
        "content_digest": current.content_digest.clone(),
    });
    let bytes = serde_json::to_vec(&payload).ok()?;
    Some(OutputDiscoveryCandidate {
        reason,
        provenance: OutputDiscoveryProvenance::ExactPath,
        payload_ref: exact_path_payload_ref(&spec.output_name),
        bytes,
        source_path: Some(spec.target_path.clone()),
        baseline_status: Some(current.baseline_status),
        source: OutputDiscoveryCandidateSource::Directory(current),
    })
}

fn missing_output_decision(spec: &ExpectedOutputSpec) -> OutputDiscoveryDecision {
    OutputDiscoveryDecision {
        output_name: spec.output_name.clone(),
        output_role: spec.output_role,
        target_path: spec.target_path.clone(),
        companion_of: spec.companion_of.clone(),
        status: OutputDiscoveryStatus::Missing,
        reason: OutputDiscoveryReason::MissingAfterPrompt,
        provenance: None,
        canonical_path: None,
        root_class: spec.authorized_roots.first().map(|root| root.root_class),
        baseline_status: None,
        size_bytes: None,
        content_digest: None,
        max_bytes_applied: Some(spec.max_bytes),
        aggregate_bytes_after_acceptance: None,
        accepted_payload_ref: None,
        accepted_bytes_sha256: None,
        generated_by: None,
        diagnostics: Default::default(),
        decision_at: chrono::Utc::now(),
    }
}

fn stale_expected_output_decision(
    spec: &ExpectedOutputSpec,
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<OutputDiscoveryDecision> {
    if spec.reuse_policy != OutputReusePolicy::MustProduce {
        return None;
    }
    let metadata = pre_prompt_expected_outputs.iter().find(|metadata| {
        metadata.output_name == spec.output_name
            && metadata.target_path == spec.target_path
            && metadata.baseline_status == ExpectedPathBaselineStatus::RegularContentCaptured
    })?;
    let pre_prompt_digest = metadata.content_digest.as_deref()?;
    if exact_path_rejection_for_spec(spec, Some(&spec.target_path), filesystem).is_some() {
        return None;
    }
    let recorder = NoopDiscoveryOperationRecorder;
    let bytes = filesystem.read_file_with_cap_and_recorder(
        Path::new(&spec.target_path),
        spec.max_bytes,
        &recorder,
    )?;
    let current_digest = sha256_digest(&bytes);
    if current_digest != pre_prompt_digest {
        return None;
    }

    Some(OutputDiscoveryDecision {
        output_name: spec.output_name.clone(),
        output_role: spec.output_role,
        target_path: spec.target_path.clone(),
        companion_of: spec.companion_of.clone(),
        status: OutputDiscoveryStatus::Missing,
        reason: OutputDiscoveryReason::StaleExpectedOutput,
        provenance: Some(OutputDiscoveryProvenance::ExactPath),
        canonical_path: canonical_path_for_decision(
            Some(&spec.target_path),
            &spec.target_path,
            filesystem,
        ),
        root_class: spec.authorized_roots.first().map(|root| root.root_class),
        baseline_status: Some(metadata.baseline_status),
        size_bytes: Some(bytes.len() as u64),
        content_digest: Some(current_digest),
        max_bytes_applied: Some(spec.max_bytes),
        aggregate_bytes_after_acceptance: None,
        accepted_payload_ref: None,
        accepted_bytes_sha256: None,
        generated_by: None,
        diagnostics: Default::default(),
        decision_at: chrono::Utc::now(),
    })
}

fn rejected_output_decision(
    spec: &ExpectedOutputSpec,
    reason: OutputDiscoveryReason,
    provenance: Option<OutputDiscoveryProvenance>,
    source_path: Option<String>,
    baseline_status: Option<ExpectedPathBaselineStatus>,
    size_bytes: Option<u64>,
    max_bytes_applied: Option<u64>,
    aggregate_bytes_after_acceptance: Option<u64>,
    filesystem: &dyn DiscoveryFilesystem,
) -> OutputDiscoveryDecision {
    OutputDiscoveryDecision {
        output_name: spec.output_name.clone(),
        output_role: spec.output_role,
        target_path: spec.target_path.clone(),
        companion_of: spec.companion_of.clone(),
        status: OutputDiscoveryStatus::Rejected,
        reason,
        provenance,
        canonical_path: canonical_path_for_decision(
            source_path.as_deref(),
            &spec.target_path,
            filesystem,
        ),
        root_class: spec.authorized_roots.first().map(|root| root.root_class),
        baseline_status,
        size_bytes,
        content_digest: None,
        max_bytes_applied,
        aggregate_bytes_after_acceptance,
        accepted_payload_ref: None,
        accepted_bytes_sha256: None,
        generated_by: (spec.source_generation_owner == SourceGenerationOwner::ControlPlane)
            .then_some("control_plane".to_string()),
        diagnostics: Default::default(),
        decision_at: chrono::Utc::now(),
    }
}

fn oversized_reason_for_provenance(
    provenance: OutputDiscoveryProvenance,
    source_kind: Option<acp::DiscoveredArtifactSourceKind>,
) -> OutputDiscoveryReason {
    match (provenance, source_kind) {
        (
            OutputDiscoveryProvenance::ProviderEnvelope,
            Some(acp::DiscoveredArtifactSourceKind::ChainworksOutput),
        ) => OutputDiscoveryReason::ChainworksOutputOversized,
        (OutputDiscoveryProvenance::ProviderEnvelope, _) => {
            OutputDiscoveryReason::ProviderEnvelopeOversized
        }
        _ => OutputDiscoveryReason::Oversized,
    }
}

fn canonical_path_for_decision(
    source_path: Option<&str>,
    target_path: &str,
    filesystem: &dyn DiscoveryFilesystem,
) -> Option<String> {
    let path = source_path.unwrap_or(target_path);
    let recorder = NoopDiscoveryOperationRecorder;
    filesystem
        .canonicalize_path_with_recorder(Path::new(path), &recorder)
        .map(|path| path.to_string_lossy().into_owned())
}

pub(super) fn provider_envelope_payload_ref(output_name: &str) -> String {
    format!("provider_envelope:{output_name}")
}

fn exact_path_payload_ref(output_name: &str) -> String {
    format!("exact_path:{output_name}")
}

pub(super) fn declared_reuse_policy_payload_ref(output_name: &str) -> String {
    format!("declared_reuse_policy:{output_name}")
}

fn control_plane_payload_ref(output_name: &str) -> String {
    format!("control_plane:{output_name}")
}

pub(super) fn bounded_meta_root_artifact_paths(
    chainworks_meta_root: Option<&str>,
) -> domain::discovery::BoundedMetaRootDiscovery {
    let filesystem = StdDiscoveryFilesystem;
    bounded_meta_root_artifact_paths_with_filesystem(chainworks_meta_root, &filesystem)
}

pub(super) fn bounded_meta_root_artifact_paths_with_filesystem(
    chainworks_meta_root: Option<&str>,
    filesystem: &dyn DiscoveryFilesystem,
) -> domain::discovery::BoundedMetaRootDiscovery {
    let Some(meta_root) = chainworks_meta_root.filter(|root| !root.trim().is_empty()) else {
        warn!("P053 bounded meta-root discovery skipped: chainworks_meta_root absent");
        return domain::discovery::BoundedMetaRootDiscovery {
            root_path: String::new(),
            artifact_paths: Vec::new(),
            files_visited: 0,
            total_bytes: 0,
            latency_ms: None,
            truncated_by_file_cap: false,
            truncated_by_file_size: false,
            truncated_by_total_bytes: false,
            warnings: vec!["meta_root_absent".to_string()],
        };
    };
    let meta_root_started = Instant::now();
    let recorder = NoopDiscoveryOperationRecorder;
    let mut discovery = filesystem
        .discover_bounded_meta_root_artifacts_with_recorder(Path::new(meta_root), &recorder);
    let latency_ms = meta_root_started.elapsed().as_millis() as u64;
    discovery.latency_ms = Some(latency_ms);
    info!(
        chainworks_meta_root = %discovery.root_path,
        acp_meta_root_discovery_latency_ms = latency_ms,
        files_visited = discovery.files_visited,
        total_bytes = discovery.total_bytes,
        truncated_by_file_cap = discovery.truncated_by_file_cap,
        truncated_by_file_size = discovery.truncated_by_file_size,
        truncated_by_total_bytes = discovery.truncated_by_total_bytes,
        "P053 bounded meta-root discovery measured"
    );
    if discovery.truncated_by_file_cap
        || discovery.truncated_by_file_size
        || discovery.truncated_by_total_bytes
    {
        warn!(
            chainworks_meta_root = %discovery.root_path,
            files_visited = discovery.files_visited,
            total_bytes = discovery.total_bytes,
            truncated_by_file_cap = discovery.truncated_by_file_cap,
            truncated_by_file_size = discovery.truncated_by_file_size,
            truncated_by_total_bytes = discovery.truncated_by_total_bytes,
            "P053 bounded meta-root discovery hit caps"
        );
    }
    for warning in &discovery.warnings {
        warn!(
            chainworks_meta_root = %discovery.root_path,
            warning = %warning,
            "P053 bounded meta-root discovery warning"
        );
    }
    discovery
}
