//! The model supplies bytes by output name. Only these pre-opened descriptors
//! can be written by the adapter, after the complete named bundle validates.
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{File, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

use anyhow::{ensure, Context, Result};
use domain::discovery::{
    ExpectedPathBaselineStatus, OutputRootClass, PrePromptExpectedOutputMetadata,
    StdDiscoveryFilesystem,
};
use sha2::{Digest, Sha256};

use crate::{DiscoveredArtifact, DiscoveredArtifactSourceKind, ExecutionRequest};

const NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

pub(super) struct PrivateFile {
    file: File,
    pub baseline: PrePromptExpectedOutputMetadata,
    max: u64,
}

pub(super) fn capture(req: &ExecutionRequest) -> Result<Vec<PrivateFile>> {
    let grants = req
        .p079_repair_canonical_paths
        .as_ref()
        .context("ollama_text_scope")?;
    if req.expected_outputs.is_empty() {
        ensure!(
            grants.is_empty() && req.expected_output_paths.is_empty(),
            "ollama_text_file_scope"
        );
        return Ok(Vec::new());
    }
    let actual = req
        .expected_outputs
        .iter()
        .map(|spec| spec.output_name.as_str())
        .collect::<BTreeSet<_>>();
    let expected = NAMES.into_iter().collect::<BTreeSet<_>>();
    let paths = req
        .expected_outputs
        .iter()
        .map(|spec| &spec.target_path)
        .collect::<BTreeSet<_>>();
    ensure!(
        req.expected_outputs.len() == NAMES.len()
            && actual == expected
            && paths.len() == NAMES.len()
            && grants.len() == NAMES.len()
            && grants.iter().collect::<BTreeSet<_>>() == paths
            && req.expected_output_paths.len() == NAMES.len()
            && req.expected_output_paths.iter().collect::<BTreeSet<_>>() == paths,
        "ollama_text_file_scope"
    );
    let base = Path::new(&req.expected_outputs[0].target_path)
        .parent()
        .context("ollama_text_file_parent")?;
    let temp = std::env::temp_dir().canonicalize()?;
    let prefix = format!(
        "chainworks-file-{}-{}-",
        req.run_id,
        req.agent_execution_id
            .context("ollama_text_missing_execution")?
    );
    ensure!(
        base.parent() == Some(temp.as_path())
            && base.canonicalize()? == base
            && base
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&prefix))
                .is_some_and(|nonce| nonce.parse::<uuid::Uuid>().is_ok()),
        "ollama_text_file_parent"
    );
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(base)?;
    let owner = unsafe { libc::geteuid() };
    let meta = directory.metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == owner && meta.mode() & 0o777 == 0o700,
        "ollama_text_file_parent"
    );
    let context = crate::transport::pre_prompt_expected_output_context(req, "ollama-text", 1);
    let baselines = crate::transport::capture_pre_prompt_expected_outputs(
        &StdDiscoveryFilesystem,
        req,
        &context,
    );
    req.expected_outputs
        .iter()
        .zip(baselines)
        .map(|(spec, baseline)| {
            ensure!(
                Path::new(&spec.target_path) == base.join(&spec.output_name)
                    && spec.authorized_roots.len() == 1
                    && spec.authorized_roots[0].root_class
                        == OutputRootClass::ControlPlaneGenerated
                    && Path::new(&spec.authorized_roots[0].root_path) == base
                    && baseline.baseline_status
                        == ExpectedPathBaselineStatus::RegularContentCaptured
                    && baseline.size_bytes == Some(0),
                "ollama_text_file_baseline"
            );
            let name = CString::new(spec.output_name.as_bytes())?;
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error())
                    .context("ollama_text_output_descriptor");
            }
            let file = unsafe { File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            ensure!(
                meta.is_file()
                    && meta.uid() == owner
                    && meta.nlink() == 1
                    && meta.len() == 0
                    && meta.mode() & 0o777 == 0o600,
                "ollama_text_output_descriptor"
            );
            Ok(PrivateFile {
                file,
                baseline,
                max: spec.max_bytes,
            })
        })
        .collect()
}

pub(super) fn write(files: &mut [PrivateFile], outputs: &mut [DiscoveredArtifact]) -> Result<()> {
    ensure!(
        files.len() == outputs.len(),
        "ollama_text_incomplete_file_bundle"
    );
    let mut matched = Vec::new();
    for private in &*files {
        let mut candidates = outputs
            .iter()
            .enumerate()
            .filter(|(_, artifact)| artifact.name == private.baseline.output_name);
        let (index, output) = candidates
            .next()
            .context("ollama_text_incomplete_file_bundle")?;
        let meta = private.file.metadata()?;
        ensure!(
            candidates.next().is_none()
                && output.source_path.is_none()
                && !output.content.is_empty()
                && output.content.len() as u64 <= private.max
                && std::str::from_utf8(&output.content).is_ok()
                && meta.nlink() == 1
                && meta.len() == 0,
            "ollama_text_invalid_file_bundle"
        );
        matched.push(index);
    }
    for (private, index) in files.iter_mut().zip(matched) {
        let output = &mut outputs[index];
        private.file.write_all(&output.content)?;
        private.file.sync_all()?;
        output.content = serde_json::to_vec(&serde_json::json!({
            "mode":"direct_file_ref", "output_name":output.name, "path":private.baseline.target_path,
            "sha256":format!("{:x}", Sha256::digest(&output.content)), "size_bytes":output.content.len(),
        }))?;
        output.source_kind = DiscoveredArtifactSourceKind::ChainworksOutput;
    }
    Ok(())
}
