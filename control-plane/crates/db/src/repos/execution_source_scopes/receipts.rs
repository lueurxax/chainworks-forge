//! Closed diagnostic fields. Nothing in the persistence format is a native capability.
use anyhow::{ensure, Result};
use domain::ids::AgentExecutionId;
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{ActiveWorkflowExecution, OutputError};

#[derive(Clone, Debug, Serialize, serde::Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub uid: u32,
    pub parent_pid: u32,
    pub process_group_id: u32,
    pub start_seconds: u64,
    pub start_micros: u64,
    pub executable: PathBuf,
}

impl ProcessIdentity {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.pid > 1
                && self.pid <= i32::MAX as u32
                && self.process_group_id > 0
                && self.start_seconds > 0
                && self.start_micros < 1_000_000
                && self.executable.is_absolute()
                && self.executable.as_os_str().len() <= 4096,
            OutputError::Scope
        );
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct DirectoryIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

/// Field names mirror ACP's serialize-only cleanup manifest. A future importer
/// must independently inspect the native filesystem, label and controller.
#[derive(Debug, Serialize)]
pub struct RuntimeLayout {
    pub version: u32,
    pub scope_id: String,
    pub lifetime_label: AgentExecutionId,
    pub runtime_root: PathBuf,
    pub controller: ProcessIdentity,
    pub directories: [DirectoryIdentity; 4],
}

impl RuntimeLayout {
    pub(super) fn validate(&self, controller: &ProcessIdentity) -> Result<()> {
        ensure!(
            self.version == 1
                && &self.controller == controller
                && !self.scope_id.is_empty()
                && self.scope_id.len() <= 128
                && self
                    .scope_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            OutputError::Scope
        );
        let root = &self.runtime_root;
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("cws-"))
            .ok_or(OutputError::Scope)?;
        ensure!(
            name.len() == 32
                && name
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                && root.parent() == Some(Path::new("/private/tmp")),
            OutputError::Scope
        );
        let expected = BTreeSet::from([
            root.clone(),
            root.join("state"),
            root.join("control"),
            root.join("seal"),
        ]);
        ensure!(
            self.directories
                .iter()
                .map(|d| d.path.clone())
                .collect::<BTreeSet<_>>()
                == expected
                && self.directories.iter().all(|d| d.inode > 0)
                && self
                    .directories
                    .iter()
                    .map(|d| (d.device, d.inode))
                    .collect::<BTreeSet<_>>()
                    .len()
                    == 4,
            OutputError::Scope
        );
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct ObservationReceipt {
    pub identity: ProcessIdentity,
    pub scope_id: String,
    pub lifetime_label: AgentExecutionId,
    pub provider: String,
    pub agent_execution_id: AgentExecutionId,
    pub cwd: PathBuf,
    pub profile_sha256: String,
    pub runtime_sha256: String,
    pub args_sha256: String,
    pub session_configuration_sha256: String,
    pub environment_hmac_sha256: String,
    pub prompt_blocks_sha256: String,
    pub request_sha256: String,
}

impl ObservationReceipt {
    pub(super) fn validate(
        &self,
        active: &ActiveWorkflowExecution,
        layout: &RuntimeLayout,
    ) -> Result<()> {
        self.identity.validate()?;
        ensure!(
            self.identity.uid == layout.controller.uid
                && self.identity.pid != layout.controller.pid
                && self.scope_id == layout.scope_id
                && self.lifetime_label == layout.lifetime_label
                && self.provider == active.facts().provider
                && self.agent_execution_id.to_string() == active.facts().agent_execution_id
                && self.cwd == layout.runtime_root.join("state"),
            OutputError::Scope
        );
        for hash in [
            &self.profile_sha256,
            &self.runtime_sha256,
            &self.args_sha256,
            &self.session_configuration_sha256,
            &self.environment_hmac_sha256,
            &self.prompt_blocks_sha256,
            &self.request_sha256,
        ] {
            ensure!(
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
                OutputError::Scope
            );
        }
        Ok(())
    }
}
