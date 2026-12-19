use anyhow::Context;
use chrono::Utc;
use domain::ids::AgentExecutionId;
use domain::xcode_runtime::{
    XcodeHostExecutorEvent, XcodeRuntimeObservationUpdate, XcodeShimEvent, XcodeShimInvocationEvent,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::process::Command;
use uuid::Uuid;

/// Implemented by the server runtime that owns project admission and the journal fence.
#[async_trait::async_trait]
pub trait XcodeShimDispatchAuthority: Send + Sync {
    async fn dispatch(
        &self,
        invocation_id: AgentExecutionId,
        operation_key: Uuid,
        request: XcodeShimDispatchRequest,
        config: &XcodeHostExecutorProcessConfig,
        observation_sink: &dyn crate::XcodeRuntimeObservationSink,
    ) -> anyhow::Result<XcodeShimDispatchOutcome>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XcodeShimRouteDecision {
    HostExecutor,
    XcrunPassthrough,
    Reject,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimCommandPolicy {
    pub invoked_tool: String,
    pub args: Vec<String>,
    pub decision: XcodeShimRouteDecision,
    pub reason_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimProcessBinding {
    pub pid: u32,
    pub uid: u32,
    #[serde(default)]
    pub parent_pid: Option<u32>,
    #[serde(default)]
    pub ancestor_pids: Vec<u32>,
    #[serde(default)]
    pub start_time_fingerprint: Option<String>,
    #[serde(default)]
    pub executable_fingerprint: Option<String>,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XcodeShimPeerCredentials {
    pub pid: u32,
    pub uid: u32,
}

#[cfg(unix)]
pub trait XcodeShimProcessInspector: Send + Sync {
    fn inspect_peer(
        &self,
        credentials: XcodeShimPeerCredentials,
    ) -> anyhow::Result<XcodeShimProcessBinding>;
}

#[cfg(unix)]
#[async_trait::async_trait]
pub trait XcodeShimGrantResolver: Send + Sync {
    async fn resolve_grant(&self, token_id: &str) -> anyhow::Result<XcodeShimResolvedDispatch>;

    fn requires_headless_authority(&self) -> bool {
        false
    }

    /// Legacy fixture route. The production registry must override this method.
    async fn dispatch_authorized(
        &self,
        _operation_key: Option<Uuid>,
        request: XcodeShimDispatchRequest,
        config: &XcodeHostExecutorProcessConfig,
        observation_sink: &dyn crate::XcodeRuntimeObservationSink,
    ) -> anyhow::Result<XcodeShimDispatchOutcome> {
        Ok(dispatch_xcode_shim_request(request, config, observation_sink).await)
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultXcodeShimProcessInspector;

#[cfg(unix)]
impl XcodeShimProcessInspector for DefaultXcodeShimProcessInspector {
    fn inspect_peer(
        &self,
        credentials: XcodeShimPeerCredentials,
    ) -> anyhow::Result<XcodeShimProcessBinding> {
        inspect_xcode_shim_process_binding(credentials.pid, credentials.uid)
    }
}

#[cfg(unix)]
#[derive(Clone, Debug)]
pub struct XcodeShimResolvedDispatch {
    pub grant: XcodeShimDispatchGrant,
    pub active_prompt: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimDispatchGrant {
    pub token_id: String,
    pub token_sha256: String,
    pub lease_id: String,
    pub provider_process: XcodeShimProcessBinding,
    pub issued_at_epoch_ms: i64,
    pub expires_at_epoch_ms: i64,
    #[serde(default = "default_active_prompt_required")]
    pub active_prompt_required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcodeShimGrantRecord {
    pub grant: XcodeShimDispatchGrant,
    pub active_prompt: bool,
}

pub trait XcodeShimGrantStore: Send + Sync {
    fn bind_xcode_shim_invocation(&self, _token_id: &str, _invocation_id: AgentExecutionId) {}
    fn insert_xcode_shim_grant(&self, record: XcodeShimGrantRecord);
    fn set_xcode_shim_grant_active_prompt(&self, token_id: &str, active_prompt: bool) -> bool;
    fn remove_xcode_shim_grant(&self, token_id: &str) -> Option<XcodeShimGrantRecord>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimDispatchAttempt {
    pub token_id: String,
    pub token_secret: String,
    pub peer_process: XcodeShimProcessBinding,
    pub now_epoch_ms: i64,
    #[serde(default)]
    pub active_prompt: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimDispatchAuthorization {
    pub allowed: bool,
    pub reason_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeShimDispatchRequest {
    pub agent_execution_id: Option<AgentExecutionId>,
    pub grant: XcodeShimDispatchGrant,
    pub attempt: XcodeShimDispatchAttempt,
    pub plan_input: XcodeHostExecutorPlanInput,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeShimDispatchOutcome {
    pub authorization: XcodeShimDispatchAuthorization,
    pub policy: XcodeShimCommandPolicy,
    pub plan: Option<XcodeHostExecutorPlan>,
    pub process_output: Option<XcodeHostExecutorProcessOutput>,
    pub exit_status: i64,
    pub reason_code: Option<String>,
}

impl XcodeShimDispatchOutcome {
    fn redacted_for_socket_response(mut self) -> Self {
        self.policy = self.policy.redacted_for_socket_response();
        self.plan = self.plan.map(XcodeHostExecutorPlan::redacted_for_socket_response);
        self.process_output = self
            .process_output
            .map(XcodeHostExecutorProcessOutput::redacted_for_socket_response);
        self.reason_code = redact_opt(self.reason_code);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeShimSocketDispatchRequest {
    #[serde(default)]
    pub operation_key: Option<Uuid>,
    #[serde(default)]
    pub agent_execution_id: Option<AgentExecutionId>,
    pub token_id: String,
    pub token_secret: String,
    pub now_epoch_ms: i64,
    #[serde(default)]
    pub active_prompt: bool,
    pub plan_input: XcodeHostExecutorPlanInput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeHostExecutorSimulatorCandidate {
    pub name: String,
    pub udid: String,
    #[serde(default)]
    pub runtime: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeHostExecutorPlanInput {
    pub invoked_tool: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: String,
    pub workspace_root: String,
    #[serde(default)]
    pub provider_env: BTreeMap<String, String>,
    #[serde(default)]
    pub simulator_candidates: Vec<XcodeHostExecutorSimulatorCandidate>,
    /// P066 T11: Toolchain mapping root for xcodebuild argument rewriting.
    /// When present, `-derivedDataPath` and `-clonedSourcePackagesDirPath` are
    /// injected into xcodebuild invocations. TMPDIR is also derived from this
    /// root rather than from arbitrary provider env.
    #[serde(default)]
    pub toolchain_mapping_root: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeHostExecutorPlan {
    pub tool: String,
    pub argv: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_allowlist_applied: Vec<String>,
    #[serde(default)]
    pub env_dropped_from_provider: Vec<String>,
    pub selected_simulator_id: Option<String>,
}

impl XcodeHostExecutorPlan {
    fn redacted_for_socket_response(mut self) -> Self {
        self.argv = redact_vec(self.argv);
        self.cwd = redact_sensitive_text(&self.cwd);
        self.env = self
            .env
            .into_iter()
            .map(|(k, v)| (k, redact_sensitive_text(&v)))
            .collect();
        self.selected_simulator_id = redact_opt(self.selected_simulator_id);
        self
    }
}

#[derive(Clone, Debug)]
pub struct XcodeHostExecutorProcessConfig {
    pub tool_paths: BTreeMap<String, String>,
    pub timeout: Duration,
}

impl Default for XcodeHostExecutorProcessConfig {
    fn default() -> Self {
        Self {
            tool_paths: BTreeMap::new(),
            timeout: Duration::from_secs(300),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeHostExecutorProcessOutput {
    pub event: XcodeHostExecutorEvent,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub process_group_settled: bool,
}

impl XcodeHostExecutorProcessOutput {
    fn redacted_for_socket_response(mut self) -> Self {
        self.event.argv = redact_vec(self.event.argv);
        self.event.cwd = redact_sensitive_text(&self.event.cwd);
        self.event.selected_simulator_id = redact_opt(self.event.selected_simulator_id);
        self.stdout = redact_sensitive_text(&self.stdout);
        self.stderr = redact_sensitive_text(&self.stderr);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeHostExecutorPlanError {
    pub reason_code: String,
    #[serde(default)]
    pub candidate_simulator_ids: Vec<String>,
}

impl XcodeShimDispatchGrant {
    pub fn new(
        token_id: impl Into<String>,
        token_secret: impl AsRef<str>,
        lease_id: impl Into<String>,
        provider_process: XcodeShimProcessBinding,
        issued_at_epoch_ms: i64,
        expires_at_epoch_ms: i64,
    ) -> Self {
        Self {
            token_id: token_id.into(),
            token_sha256: sha256_hex(token_secret.as_ref()),
            lease_id: lease_id.into(),
            provider_process,
            issued_at_epoch_ms,
            expires_at_epoch_ms,
            active_prompt_required: true,
        }
    }

    pub fn authorize(&self, attempt: &XcodeShimDispatchAttempt) -> XcodeShimDispatchAuthorization {
        let p = &self.provider_process;
        let peer = &attempt.peer_process;
        let err = if self.token_id != attempt.token_id {
            Some("p051_shim_token_id_mismatch")
        } else if self.token_sha256 != sha256_hex(&attempt.token_secret) {
            Some("p051_shim_token_mismatch")
        } else if attempt.now_epoch_ms < self.issued_at_epoch_ms {
            Some("p051_shim_token_not_yet_valid")
        } else if attempt.now_epoch_ms > self.expires_at_epoch_ms {
            Some("p051_shim_token_stale")
        } else if self.active_prompt_required && !attempt.active_prompt {
            Some("p051_shim_no_active_prompt")
        } else if p.uid != peer.uid {
            Some("p051_shim_peer_uid_mismatch")
        } else if !self.peer_process_matches_bound_provider(peer) {
            Some("p051_shim_peer_pid_mismatch")
        } else if p.pid == peer.pid && p.parent_pid != peer.parent_pid {
            Some("p051_shim_process_tree_mismatch")
        } else if p.pid == peer.pid && p.start_time_fingerprint != peer.start_time_fingerprint {
            Some("p051_shim_process_start_mismatch")
        } else if p.pid == peer.pid && p.executable_fingerprint != peer.executable_fingerprint {
            Some("p051_shim_process_fingerprint_mismatch")
        } else {
            None
        };
        match err {
            Some(code) => reject(code),
            None => XcodeShimDispatchAuthorization { allowed: true, reason_code: None },
        }
    }

    fn peer_process_matches_bound_provider(&self, peer_process: &XcodeShimProcessBinding) -> bool {
        self.provider_process.pid == peer_process.pid
            || peer_process.parent_pid == Some(self.provider_process.pid)
            || peer_process
                .ancestor_pids
                .iter()
                .any(|ancestor_pid| *ancestor_pid == self.provider_process.pid)
    }
}

#[cfg(unix)]
pub fn current_process_uid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(unix)]
pub fn inspect_xcode_shim_process_binding(
    pid: u32,
    uid: u32,
) -> anyhow::Result<XcodeShimProcessBinding> {
    let parent_pid = lookup_parent_pid(pid)?;
    let ancestor_pids = process_ancestor_pids(pid)?;
    let start_time_fingerprint = process_start_time_fingerprint(pid)?;
    let executable_fingerprint = process_executable_fingerprint(pid)?;
    Ok(XcodeShimProcessBinding {
        pid,
        uid,
        parent_pid,
        ancestor_pids,
        start_time_fingerprint,
        executable_fingerprint,
    })
}

#[cfg(unix)]
fn process_ancestor_pids(pid: u32) -> anyhow::Result<Vec<u32>> {
    let mut ancestors = Vec::new();
    let mut current = pid;
    for _ in 0..16 {
        let Some(parent) = lookup_parent_pid(current)? else {
            break;
        };
        if parent == 0 || parent == current || ancestors.contains(&parent) {
            break;
        }
        ancestors.push(parent);
        if parent == 1 {
            break;
        }
        current = parent;
    }
    Ok(ancestors)
}

#[cfg(unix)]
fn lookup_parent_pid(pid: u32) -> anyhow::Result<Option<u32>> {
    let Some(trimmed) = ps_field_with_context(pid, "ppid", "xcode_shim_parent_pid_lookup_failed")?
    else {
        return Ok(None);
    };
    Ok(Some(
        trimmed
            .parse::<u32>()
            .context("xcode_shim_parent_pid_parse_failed")?,
    ))
}

#[cfg(unix)]
fn process_start_time_fingerprint(pid: u32) -> anyhow::Result<Option<String>> {
    Ok(ps_field(pid, "lstart")?.map(|value| sha256_hex(&value)))
}

#[cfg(unix)]
fn process_executable_fingerprint(pid: u32) -> anyhow::Result<Option<String>> {
    let Some(command_identity) = ps_field(pid, "comm")? else {
        return Ok(None);
    };
    if let Some(path) = resolve_process_command_path(&command_identity) {
        if let Ok(bytes) = std::fs::read(&path) {
            return Ok(Some(format!("{:x}", Sha256::digest(bytes))));
        }
        return Ok(Some(sha256_hex(&path.to_string_lossy())));
    }
    Ok(Some(sha256_hex(&command_identity)))
}

#[cfg(unix)]
fn ps_field(pid: u32, field: &str) -> anyhow::Result<Option<String>> {
    ps_field_with_context(pid, field, &format!("xcode_shim_ps_lookup_failed:{field}"))
}

#[cfg(unix)]
fn ps_field_with_context(pid: u32, field: &str, err_ctx: &str) -> anyhow::Result<Option<String>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output()
        .with_context(|| err_ctx.to_string())?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!value.is_empty()).then_some(value))
}

#[cfg(unix)]
fn resolve_process_command_path(command_identity: &str) -> Option<PathBuf> {
    let path = Path::new(command_identity);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(command_identity);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

impl XcodeShimCommandPolicy {
    pub fn evaluate(invoked_tool: impl AsRef<str>, args: &[String]) -> Self {
        let invoked_tool = basename(invoked_tool.as_ref());
        let (decision, reason_code) = match invoked_tool.as_str() {
            "xcodebuild" | "simctl" => (XcodeShimRouteDecision::HostExecutor, None),
            "mcpbridge" => (
                XcodeShimRouteDecision::Reject,
                Some("p051_shim_mcpbridge_broker_only".to_string()),
            ),
            "xcrun" => evaluate_xcrun(args),
            _ => (
                XcodeShimRouteDecision::Reject,
                Some("p051_shim_unknown_tool".to_string()),
            ),
        };

        Self {
            invoked_tool,
            args: args.to_vec(),
            decision,
            reason_code,
        }
    }

    pub fn is_allowed(&self) -> bool {
        self.decision != XcodeShimRouteDecision::Reject
    }

    fn redacted_for_socket_response(mut self) -> Self {
        self.args = redact_vec(self.args);
        self.reason_code = redact_opt(self.reason_code);
        self
    }
}

impl XcodeHostExecutorPlan {
    pub fn build(input: XcodeHostExecutorPlanInput) -> Result<Self, XcodeHostExecutorPlanError> {
        let policy = XcodeShimCommandPolicy::evaluate(&input.invoked_tool, &input.args);
        if policy.decision != XcodeShimRouteDecision::HostExecutor {
            return Err(plan_error(
                policy
                    .reason_code
                    .unwrap_or_else(|| "p051_host_executor_not_allowed".to_string()),
            ));
        }

        let (tool, host_args) = host_executor_invocation(&input.invoked_tool, &input.args)?;
        let cwd = resolve_cwd_inside_workspace(&input.cwd, &input.workspace_root)?;
        let (mut argv, selected_simulator_id) =
            rewrite_destination_to_simulator_id(&host_args, &input.simulator_candidates)?;
        let (mut env, env_allowlist_applied, env_dropped_from_provider) =
            apply_host_executor_env_allowlist(input.provider_env);

        // P066 T11: Inject toolchain mapping arguments for xcodebuild.
        // When a toolchain_mapping_root is provided, -derivedDataPath and
        // -clonedSourcePackagesDirPath are injected and TMPDIR is derived from
        // the adapter-owned mapping root rather than arbitrary provider env.
        if let Some(ref mapping_root) = input.toolchain_mapping_root {
            if tool == "xcodebuild" {
                let derived_data = mapping_root.join("DerivedData");
                let source_packages = mapping_root.join("SourcePackages");
                argv.extend_from_slice(&[
                    "-derivedDataPath".to_string(),
                    derived_data.to_string_lossy().to_string(),
                    "-clonedSourcePackagesDirPath".to_string(),
                    source_packages.to_string_lossy().to_string(),
                ]);
            }
            // TMPDIR derives from adapter-owned mapping state, not provider env.
            env.insert(
                "TMPDIR".to_string(),
                mapping_root.join("tmp").to_string_lossy().to_string(),
            );
        }

        Ok(Self {
            tool,
            argv,
            cwd,
            env,
            env_allowlist_applied,
            env_dropped_from_provider,
            selected_simulator_id,
        })
    }

    pub async fn execute_process(
        &self,
        config: &XcodeHostExecutorProcessConfig,
    ) -> Result<XcodeHostExecutorProcessOutput, XcodeHostExecutorPlanError> {
        execute_host_command(
            &self.tool,
            &self.argv,
            &self.cwd,
            &self.env,
            self.env_allowlist_applied.clone(),
            self.env_dropped_from_provider.clone(),
            self.selected_simulator_id.clone(),
            config,
            "p051_host_executor_spawn_failed",
            "p051_host_executor_timeout",
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_host_command(
    tool: &str,
    argv: &[String],
    cwd: &str,
    env: &BTreeMap<String, String>,
    env_allowlist_applied: Vec<String>,
    env_dropped_from_provider: Vec<String>,
    selected_simulator_id: Option<String>,
    config: &XcodeHostExecutorProcessConfig,
    spawn_err: &str,
    timeout_err: &str,
) -> Result<XcodeHostExecutorProcessOutput, XcodeHostExecutorPlanError> {
    let executable = config
        .tool_paths
        .get(tool)
        .cloned()
        .unwrap_or_else(|| tool.to_string());
    let started_at = Utc::now();
    let timer = Instant::now();
    let mut command = Command::new(executable);
    command
        .args(argv)
        .current_dir(cwd)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(config.timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err(plan_error(spawn_err)),
        Err(_) => return Err(plan_error(timeout_err)),
    };
    let duration_ms = timer.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let exit_status = output.status.code().unwrap_or(-1) as i64;
    Ok(XcodeHostExecutorProcessOutput {
        process_group_settled: false,
        event: XcodeHostExecutorEvent {
            ts: started_at,
            tool: tool.to_string(),
            argv: argv.to_vec(),
            cwd: cwd.to_string(),
            host_env_disposition: "allowlist_applied".to_string(),
            env_allowlist_applied,
            env_dropped_from_provider,
            selected_simulator_id,
            exit_status,
            duration_ms,
        },
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Server-pinned script identity, not a client-supplied authority document.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct XcodeCanonicalGateIdentity {
    pub root: PathBuf,
    pub root_device: u64,
    pub root_inode: u64,
    pub script_path: PathBuf,
    pub script_device: u64,
    pub script_inode: u64,
    pub script_sha256: String,
    pub gate: String,
    pub args: Vec<String>,
}

// This is the closed positional schema of scripts/test-gate.sh, not shell parsing.
fn canonical_gate_name(args: &[String]) -> anyhow::Result<&str> {
    anyhow::ensure!(args.len() <= 1, "xcode_gate_invalid_arguments");
    let gate = args.first().map(String::as_str).unwrap_or("list");
    const NAMED_GATES: &[&str] = &[
        "list", "guardrails", "build", "fast", "full", "ui-smoke", "agent-context-skills",
        "codex-planned-variant-slice", "xcode-headless-shim", "xcode-headless-catalog",
        "xcode-headless-project-trust", "xcode-headless-host-startup", "p051-scaffold",
        "p079-swift-readback", "p086-continuation-preflight", "p086-continuation-readback",
        "p086-continuation-negative-fixtures", "p086-continuation-operator-report",
    ];
    const PROPOSAL_SUFFIXES: &[&str] = &[
        "006", "012", "013", "014", "015", "017", "018", "019", "022", "024", "025", "026", "027",
        "027r", "029", "029-mcp", "031", "031-readiness", "032", "033", "036", "037", "041", "042",
        "042-swift", "042-packaging", "043", "044", "045", "046", "047", "048", "050", "051",
        "053", "054", "054-v1-retirement", "057", "058", "060", "060-baseline", "060-storage",
        "060-router-fixtures", "060-snapshot-inventory", "060-fixed-quartet", "060-ticket-map",
        "060-calibration", "061", "064", "065", "066", "072", "075", "076", "077", "077-ui",
        "078", "079", "080", "081", "082", "083", "084", "085", "086", "087", "088", "089",
        "089-temp-inventory", "090", "091", "092", "093", "094", "096",
    ];
    match gate {
        "-h" | "--help" => Ok("list"),
        other if NAMED_GATES.contains(&other) => Ok(other),
        other => {
            let suffix = other
                .strip_prefix("proposal-")
                .or_else(|| other.strip_prefix('p'))
                .ok_or_else(|| anyhow::anyhow!("xcode_gate_unknown_gate"))?;
            anyhow::ensure!(PROPOSAL_SUFFIXES.contains(&suffix), "xcode_gate_unknown_gate");
            Ok(gate)
        }
    }
}

#[cfg(unix)]
pub fn pin_headless_canonical_gate(
    root: &Path,
    args: &[String],
) -> anyhow::Result<XcodeCanonicalGateIdentity> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let gate = canonical_gate_name(args)?.to_owned();
    let root = root.canonicalize().context("xcode_gate_root_missing")?;
    let root_metadata = std::fs::metadata(&root)?;
    anyhow::ensure!(root_metadata.is_dir(), "xcode_gate_root_not_directory");
    let script_path = root.join("scripts/test-gate.sh");
    anyhow::ensure!(
        script_path.canonicalize()? == script_path,
        "xcode_gate_script_redirected"
    );
    let file = std::fs::File::open(&script_path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "xcode_gate_script_not_file");
    let mut source = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut source)?;
    anyhow::ensure!(
        source.len() <= 4 * 1024 * 1024,
        "xcode_gate_script_too_large"
    );
    Ok(XcodeCanonicalGateIdentity {
        root,
        root_device: root_metadata.dev(),
        root_inode: root_metadata.ino(),
        script_path,
        script_device: metadata.dev(),
        script_inode: metadata.ino(),
        script_sha256: format!("{:x}", Sha256::digest(&source)),
        gate,
        args: args.to_vec(),
    })
}

#[cfg(unix)]
struct GateProcessGroup(Option<u32>);

#[cfg(unix)]
impl GateProcessGroup {
    fn stop(&mut self) {
        if let Some(pid) = self.0.take() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
impl Drop for GateProcessGroup {
    fn drop(&mut self) {
        // The child owns its process group. Also stop descendants on cancellation/drop.
        self.stop();
    }
}

#[cfg(unix)]
#[derive(Default)]
struct GateOutput {
    retained: Vec<u8>,
    truncated: bool,
}

#[cfg(unix)]
impl GateOutput {
    async fn drain(
        &mut self,
        mut reader: impl tokio::io::AsyncRead + Unpin,
    ) -> std::io::Result<()> {
        let mut buffer = [0u8; 8192];
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                return Ok(());
            }
            let keep = count.min((64usize * 1024).saturating_sub(self.retained.len()));
            self.retained.extend_from_slice(&buffer[..keep]);
            self.truncated |= keep < count;
        }
    }

    fn text(mut self) -> String {
        let mut text = String::from_utf8_lossy(&self.retained).into_owned();
        if text.len() > 64 * 1024 {
            let mut end = 64 * 1024;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            self.truncated = true;
        }
        if self.truncated {
            text.push_str("\n[xcode gate output truncated]\n");
        }
        text
    }
}

#[cfg(target_os = "macos")]
fn gate_group_has_children(leader: u32) -> std::io::Result<bool> {
    unsafe extern "C" {
        fn proc_listpids(
            kind: u32,
            info: u32,
            buffer: *mut libc::c_void,
            size: libc::c_int,
        ) -> libc::c_int;
    }
    let mut pids = [0i32; 4096];
    let capacity = std::mem::size_of_val(&pids) as libc::c_int;
    let bytes = unsafe { proc_listpids(2, leader, pids.as_mut_ptr().cast(), capacity) };
    if bytes <= 0 || bytes >= capacity || bytes as usize % std::mem::size_of::<i32>() != 0 {
        return Err(std::io::Error::other("xcode_gate_group_inspection_failed"));
    }
    Ok(pids[..bytes as usize / std::mem::size_of::<i32>()]
        .iter()
        .any(|pid| *pid > 0 && *pid != leader as i32))
}

#[cfg(target_os = "linux")]
fn gate_group_has_children(leader: u32) -> std::io::Result<bool> {
    for (index, entry) in std::fs::read_dir("/proc")?.enumerate() {
        if index > 65536 {
            return Err(std::io::Error::other("xcode_gate_group_inspection_limit"));
        }
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == leader {
            continue;
        }
        let stat = match std::fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let fields = stat
            .rsplit_once(')')
            .ok_or_else(|| std::io::Error::other("xcode_gate_group_stat"))?
            .1;
        if fields
            .split_whitespace()
            .nth(2)
            .and_then(|value| value.parse::<u32>().ok())
            == Some(leader)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn gate_group_has_children(_leader: u32) -> std::io::Result<bool> {
    Err(std::io::Error::other(
        "xcode_gate_group_inspection_unsupported",
    ))
}

#[cfg(unix)]
async fn wait_gate_group_terminal(leader: u32) -> std::io::Result<()> {
    loop {
        let exited = {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    leader as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            unsafe { info.assume_init() }.si_signo != 0
        };
        // WNOWAIT pins the zombie leader so its PID/PGID cannot be recycled before cleanup.
        if exited && !gate_group_has_children(leader)? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
struct GateCancellation(Option<tokio::sync::oneshot::Sender<()>>);

#[cfg(unix)]
impl Drop for GateCancellation {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            let _ = cancel.send(());
        }
    }
}

#[cfg(unix)]
async fn drive_gate_process(
    mut command: Command,
    deadline: Duration,
    mut cancel: tokio::sync::oneshot::Receiver<()>,
) -> anyhow::Result<(i64, Option<String>, String, String, bool)> {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Ok((
                126,
                Some("xcode_gate_spawn_failed".into()),
                String::new(),
                String::new(),
                false,
            ))
        }
    };
    let pid = child.id().context("xcode_gate_child_pid_missing")?;
    let mut group = GateProcessGroup(Some(pid));
    let stdout = child.stdout.take().context("xcode_gate_stdout_missing")?;
    let stderr = child.stderr.take().context("xcode_gate_stderr_missing")?;
    let mut output = GateOutput::default();
    let mut errors = GateOutput::default();
    let completed = tokio::select! {
        result = tokio::time::timeout(deadline, async {
            tokio::try_join!(output.drain(stdout), errors.drain(stderr), wait_gate_group_terminal(pid))?;
            Ok::<_, std::io::Error>(())
        }) => match result {
            Ok(Ok(())) => None,
            Ok(Err(_)) => Some("xcode_gate_cleanup_unverified"),
            Err(_) => Some("xcode_gate_timeout"),
        },
        _ = &mut cancel => Some("xcode_gate_cancelled"),
    };
    if completed.is_some() {
        group.stop();
        let _ = tokio::time::timeout(Duration::from_secs(1), wait_gate_group_terminal(pid)).await;
    }
    let status = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    // Never signal a PGID after reaping its leader, even on a failed wait.
    group.0 = None;
    let (code, reason, settled) = match (completed, status) {
        (Some(reason), _) => (
            if reason == "xcode_gate_timeout" { 124 } else { -1 },
            Some(reason.to_owned()),
            false,
        ),
        (None, Ok(Ok(status))) => match status.code() {
            Some(0) => (0, None, true),
            Some(code) => (i64::from(code), Some("xcode_gate_nonzero_exit".into()), true),
            None => (-1, Some("xcode_gate_signaled".into()), true),
        },
        (None, _) => (-1, Some("xcode_gate_wait_failed".into()), false),
    };
    Ok((code, reason, output.text(), errors.text(), settled))
}

/// Low-level execution only: the parent must already hold the journal fence and permit,
/// and replace request root/cwd/env with the prepared server binding before calling.
#[cfg(unix)]
pub async fn dispatch_headless_canonical_gate(
    request: XcodeShimDispatchRequest,
    identity: &XcodeCanonicalGateIdentity,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    let input = &request.plan_input;
    anyhow::ensure!(input.invoked_tool == "chainworks-test-gate", "xcode_shim_use_canonical_gate");
    anyhow::ensure!(input.args == identity.args, "xcode_gate_arguments_changed");
    anyhow::ensure!(
        Path::new(&input.workspace_root).canonicalize()? == identity.root
            && Path::new(&input.cwd).canonicalize()? == identity.root,
        "xcode_gate_root_changed"
    );
    let mut attempt = request.attempt.clone();
    attempt.now_epoch_ms = Utc::now().timestamp_millis();
    let authorization = request.grant.authorize(&attempt);
    anyhow::ensure!(authorization.allowed && attempt.active_prompt, "xcode_gate_authorization_rejected");
    anyhow::ensure!(
        pin_headless_canonical_gate(&identity.root, &input.args)? == *identity,
        "xcode_gate_script_identity_changed"
    );

    let mut env = input.provider_env.clone();
    let shim_dir = env.get("CHAINWORKS_XCODE_SHIM_DIR").cloned();
    let dropped: Vec<String> = env
        .keys()
        .filter(|k| {
            k.starts_with("CHAINWORKS_XCODE_SHIM_")
                || matches!(k.as_str(), "CHAINWORKS_TEST_GATE_ROOT_DIR" | "BASH_ENV" | "ENV")
                || k.starts_with("BASH_FUNC_")
                || k.starts_with("DYLD_")
                || k.starts_with("LD_")
        })
        .cloned()
        .collect();
    for key in &dropped {
        env.remove(key);
    }
    let sanitized_path = match env.get("PATH").cloned() {
        Some(path) => {
            let paths: Vec<_> = std::env::split_paths(&path)
                .filter(|p| {
                    p.is_absolute()
                        && shim_dir.as_ref().is_none_or(|shim| p != Path::new(shim))
                        && !p.join("chainworks-test-gate").exists()
                })
                .collect();
            std::env::join_paths(paths)?.to_string_lossy().into_owned()
        }
        None => "/usr/bin:/bin:/usr/sbin:/sbin".into(),
    };
    env.insert("PATH".into(), sanitized_path);
    let plan = XcodeHostExecutorPlan {
        tool: identity.script_path.to_string_lossy().into_owned(),
        argv: input.args.clone(),
        cwd: identity.root.to_string_lossy().into_owned(),
        env_allowlist_applied: env.keys().cloned().collect(),
        env,
        env_dropped_from_provider: dropped,
        selected_simulator_id: None,
    };
    let policy = XcodeShimCommandPolicy {
        invoked_tool: input.invoked_tool.clone(),
        args: input.args.clone(),
        decision: XcodeShimRouteDecision::HostExecutor,
        reason_code: None,
    };
    let (started_at, timer) = (Utc::now(), Instant::now());
    // Fixed interpreter + exact script file + argv: no shell command text or tool-path overrides.
    let mut command = Command::new("/bin/bash");
    command
        .arg(&identity.script_path)
        .args(&identity.args)
        .current_dir(&identity.root)
        .env_clear()
        .envs(&plan.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let (cancel, receiver) = tokio::sync::oneshot::channel();
    let mut cancellation = GateCancellation(Some(cancel));
    // Cancellation notifies, never aborts, the owning driver. It joins drains and reaps.
    let driver = tokio::spawn(drive_gate_process(
        command,
        config.timeout.min(Duration::from_secs(86400)),
        receiver,
    ));
    let (exit_status, reason_code, stdout, stderr, process_group_settled) = driver.await??;
    cancellation.0 = None;
    let process_output = XcodeHostExecutorProcessOutput {
        process_group_settled,
        event: XcodeHostExecutorEvent {
            ts: started_at,
            tool: plan.tool.clone(),
            argv: plan.argv.clone(),
            cwd: plan.cwd.clone(),
            host_env_disposition: "server_owned_shim_cleared".into(),
            env_allowlist_applied: plan.env_allowlist_applied.clone(),
            env_dropped_from_provider: plan.env_dropped_from_provider.clone(),
            selected_simulator_id: None,
            exit_status,
            duration_ms: timer.elapsed().as_millis().min(i64::MAX as u128) as i64,
        },
        stdout,
        stderr,
    };
    record_shim_invocation(
        request.agent_execution_id, &request.grant, &attempt, input, &policy,
        reason_code.as_deref().unwrap_or("canonical_gate"), exit_status, observation_sink,
    ).await;
    record_host_executor_event(request.agent_execution_id, process_output.event.clone(), observation_sink).await;
    Ok(XcodeShimDispatchOutcome {
        authorization,
        policy,
        plan: Some(plan),
        process_output: Some(process_output),
        exit_status,
        reason_code,
    })
}

pub async fn dispatch_xcode_shim_request(
    request: XcodeShimDispatchRequest,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) -> XcodeShimDispatchOutcome {
    let policy = XcodeShimCommandPolicy::evaluate(
        &request.plan_input.invoked_tool,
        &request.plan_input.args,
    );
    let authorization = request.grant.authorize(&request.attempt);
    if !authorization.allowed {
        let reason_code = authorization.reason_code.clone();
        let reason_label = reason_code
            .as_deref()
            .unwrap_or("p051_shim_authorization_rejected")
            .to_string();
        return finish_shim_dispatch(
            &request, authorization, policy, None, None, 126, &reason_label, reason_code, observation_sink,
        ).await;
    }
    if policy.decision == XcodeShimRouteDecision::XcrunPassthrough {
        return match execute_xcrun_passthrough_process(&request.plan_input, config).await {
            Ok(output) => {
                let exit = output.event.exit_status;
                finish_shim_dispatch(
                    &request, authorization, policy, None, Some(output), exit, "xcrun_passthrough", None, observation_sink,
                ).await
            }
            Err(err) => {
                let reason = err.reason_code;
                finish_shim_dispatch(
                    &request, authorization, policy, None, None, 126, &reason, Some(reason.clone()), observation_sink,
                ).await
            }
        };
    }
    if policy.decision != XcodeShimRouteDecision::HostExecutor {
        let reason = policy
            .reason_code
            .clone()
            .unwrap_or_else(|| "p051_host_executor_not_allowed".to_string());
        return finish_shim_dispatch(
            &request, authorization, policy, None, None, 126, &reason, Some(reason.clone()), observation_sink,
        ).await;
    }
    let plan = match XcodeHostExecutorPlan::build(request.plan_input.clone()) {
        Ok(plan) => plan,
        Err(err) => {
            let reason = err.reason_code;
            return finish_shim_dispatch(
                &request, authorization, policy, None, None, 126, &reason, Some(reason.clone()), observation_sink,
            ).await;
        }
    };
    match plan.execute_process(config).await {
        Ok(output) => {
            let exit = output.event.exit_status;
            let event = output.event.clone();
            let outcome = finish_shim_dispatch(
                &request, authorization, policy, Some(plan), Some(output), exit, "host_executor", None, observation_sink,
            ).await;
            record_host_executor_event(request.agent_execution_id, event, observation_sink).await;
            outcome
        }
        Err(err) => {
            let reason = err.reason_code;
            finish_shim_dispatch(
                &request, authorization, policy, Some(plan), None, 126, &reason, Some(reason.clone()), observation_sink,
            ).await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn finish_shim_dispatch(
    request: &XcodeShimDispatchRequest,
    authorization: XcodeShimDispatchAuthorization,
    policy: XcodeShimCommandPolicy,
    plan: Option<XcodeHostExecutorPlan>,
    process_output: Option<XcodeHostExecutorProcessOutput>,
    exit_status: i64,
    policy_reason: &str,
    reason_code: Option<String>,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) -> XcodeShimDispatchOutcome {
    record_shim_invocation(
        request.agent_execution_id,
        &request.grant,
        &request.attempt,
        &request.plan_input,
        &policy,
        policy_reason,
        exit_status,
        observation_sink,
    )
    .await;
    XcodeShimDispatchOutcome {
        authorization,
        policy,
        plan,
        process_output,
        exit_status,
        reason_code,
    }
}

async fn execute_xcrun_passthrough_process(
    input: &XcodeHostExecutorPlanInput,
    config: &XcodeHostExecutorProcessConfig,
) -> Result<XcodeHostExecutorProcessOutput, XcodeHostExecutorPlanError> {
    let cwd = resolve_cwd_inside_workspace(&input.cwd, &input.workspace_root)?;
    let (env, env_allowlist_applied, env_dropped_from_provider) =
        apply_host_executor_env_allowlist(input.provider_env.clone());
    execute_host_command(
        "xcrun",
        &input.args,
        &cwd,
        &env,
        env_allowlist_applied,
        env_dropped_from_provider,
        None,
        config,
        "p051_xcrun_passthrough_spawn_failed",
        "p051_xcrun_passthrough_timeout",
    )
    .await
}

fn socket_to_dispatch_request(
    request: XcodeShimSocketDispatchRequest,
    grant: XcodeShimDispatchGrant,
    peer_process: XcodeShimProcessBinding,
    active_prompt: bool,
) -> XcodeShimDispatchRequest {
    XcodeShimDispatchRequest {
        agent_execution_id: request.agent_execution_id,
        grant,
        attempt: XcodeShimDispatchAttempt {
            token_id: request.token_id,
            token_secret: request.token_secret,
            peer_process,
            now_epoch_ms: request.now_epoch_ms,
            active_prompt,
        },
        plan_input: request.plan_input,
    }
}

pub async fn dispatch_xcode_shim_socket_request(
    request: XcodeShimSocketDispatchRequest,
    grant: XcodeShimDispatchGrant,
    peer_process: XcodeShimProcessBinding,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) -> XcodeShimDispatchOutcome {
    let active_prompt = request.active_prompt;
    let dispatch_request = socket_to_dispatch_request(request, grant, peer_process, active_prompt);
    dispatch_xcode_shim_request(dispatch_request, config, observation_sink).await
}

#[cfg(unix)]
async fn read_xcode_shim_socket_request<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> anyhow::Result<XcodeShimSocketDispatchRequest> {
    const LIMIT: usize = 1024 * 1024;
    let mut line = Vec::new();
    let mut bounded = reader.take((LIMIT + 1) as u64);
    let count = tokio::time::timeout(Duration::from_secs(5), bounded.read_until(b'\n', &mut line))
        .await
        .context("xcode_shim_socket_read_timeout")??;
    anyhow::ensure!(count != 0, "xcode_shim_socket_empty_request");
    anyhow::ensure!(count <= LIMIT, "xcode_shim_socket_request_too_large");
    anyhow::ensure!(
        line.last() == Some(&b'\n'),
        "xcode_shim_socket_incomplete_request"
    );
    let value = domain::xcode_contract::parse_unique_json(&line)?;
    if let Some(key) = value.get("operation_key").filter(|key| !key.is_null()) {
        let key = key.as_str().context("xcode_shim_invalid_operation_key")?;
        let parsed = Uuid::parse_str(key).context("xcode_shim_invalid_operation_key")?;
        anyhow::ensure!(
            !parsed.is_nil() && parsed.to_string() == key,
            "xcode_shim_invalid_operation_key"
        );
    }
    Ok(serde_json::from_value(value)?)
}

#[cfg(unix)]
async fn write_socket_outcome(
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    outcome: XcodeShimDispatchOutcome,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    let response_outcome = outcome.redacted_for_socket_response();
    writer
        .write_all(&serde_json::to_vec(&response_outcome)?)
        .await?;
    writer.write_all(b"\n").await?;
    Ok(response_outcome)
}

#[cfg(unix)]
pub async fn handle_xcode_shim_unix_stream(
    stream: UnixStream,
    grant: XcodeShimDispatchGrant,
    peer_process: XcodeShimProcessBinding,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    let (reader, writer) = stream.into_split();
    let request = read_xcode_shim_socket_request(&mut BufReader::new(reader)).await?;
    let outcome =
        dispatch_xcode_shim_socket_request(request, grant, peer_process, config, observation_sink)
            .await;
    write_socket_outcome(writer, outcome).await
}

#[cfg(unix)]
pub async fn handle_xcode_shim_unix_stream_with_peer_credentials(
    stream: UnixStream,
    grant: XcodeShimDispatchGrant,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
    process_inspector: &dyn XcodeShimProcessInspector,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    let credentials = xcode_shim_peer_credentials(&stream)?;
    let peer_process = process_inspector.inspect_peer(credentials)?;
    handle_xcode_shim_unix_stream(stream, grant, peer_process, config, observation_sink).await
}

#[cfg(unix)]
pub async fn handle_xcode_shim_unix_stream_with_grant_resolver(
    stream: UnixStream,
    config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
    process_inspector: &dyn XcodeShimProcessInspector,
    grant_resolver: &dyn XcodeShimGrantResolver,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    let credentials = xcode_shim_peer_credentials(&stream)?;
    let peer_process = process_inspector.inspect_peer(credentials)?;
    if grant_resolver.requires_headless_authority() {
        anyhow::ensure!(
            peer_process.pid == credentials.pid && peer_process.uid == credentials.uid,
            "xcode_shim_peer_inspection_mismatch"
        );
    }
    let (reader, writer) = stream.into_split();
    let mut request = read_xcode_shim_socket_request(&mut BufReader::new(reader)).await?;
    let resolved = grant_resolver.resolve_grant(&request.token_id).await?;
    if grant_resolver.requires_headless_authority() {
        request.agent_execution_id = None;
        request.now_epoch_ms = Utc::now().timestamp_millis();
    }
    let operation_key = request.operation_key;
    let dispatch_request =
        socket_to_dispatch_request(request, resolved.grant, peer_process, resolved.active_prompt);
    // Authentication precedes the server hook, including its journal/admission side effects.
    let outcome = if !dispatch_request.grant.authorize(&dispatch_request.attempt).allowed {
        dispatch_xcode_shim_request(dispatch_request, config, observation_sink).await
    } else {
        grant_resolver
            .dispatch_authorized(operation_key, dispatch_request, config, observation_sink)
            .await?
    };
    write_socket_outcome(writer, outcome).await
}

#[cfg(unix)]
pub fn xcode_shim_peer_credentials(
    stream: &UnixStream,
) -> anyhow::Result<XcodeShimPeerCredentials> {
    peer_credentials_from_fd(stream.as_raw_fd())
}

#[cfg(all(unix, target_os = "linux"))]
fn peer_credentials_from_fd(fd: std::os::fd::RawFd) -> anyhow::Result<XcodeShimPeerCredentials> {
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credentials.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("xcode_shim_peer_credentials_failed");
    }
    let credentials = unsafe { credentials.assume_init() };
    Ok(XcodeShimPeerCredentials {
        pid: u32::try_from(credentials.pid).context("xcode_shim_peer_pid_out_of_range")?,
        uid: credentials.uid,
    })
}

#[cfg(all(unix, target_os = "macos"))]
fn peer_credentials_from_fd(fd: std::os::fd::RawFd) -> anyhow::Result<XcodeShimPeerCredentials> {
    let mut uid = 0 as libc::uid_t;
    let mut gid = 0 as libc::gid_t;
    let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("xcode_shim_peer_uid_lookup_failed");
    }

    const SOL_LOCAL: libc::c_int = 0;
    const LOCAL_PEERPID: libc::c_int = 2;
    let mut pid = 0 as libc::pid_t;
    let mut length = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut length,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("xcode_shim_peer_pid_lookup_failed");
    }

    Ok(XcodeShimPeerCredentials {
        pid: u32::try_from(pid).context("xcode_shim_peer_pid_out_of_range")?,
        uid,
    })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn peer_credentials_from_fd(_fd: std::os::fd::RawFd) -> anyhow::Result<XcodeShimPeerCredentials> {
    anyhow::bail!("xcode_shim_peer_credentials_unsupported_platform")
}

async fn record_shim_invocation(
    agent_execution_id: Option<AgentExecutionId>,
    grant: &XcodeShimDispatchGrant,
    attempt: &XcodeShimDispatchAttempt,
    input: &XcodeHostExecutorPlanInput,
    policy: &XcodeShimCommandPolicy,
    policy_reason: &str,
    exit_status: i64,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) {
    let Some(agent_execution_id) = agent_execution_id else {
        return;
    };
    let event = XcodeShimInvocationEvent {
        ts: Utc::now(),
        tool: policy.invoked_tool.clone(),
        via_xcrun: policy.invoked_tool == "xcrun",
        argv: input.args.clone(),
        cwd: input.cwd.clone(),
        policy_decision: route_decision_label(policy.decision).to_string(),
        policy_reason: policy_reason.to_string(),
        derived_peer_pid: attempt.peer_process.pid as i64,
        derived_peer_uid: attempt.peer_process.uid as i64,
        claimed_provider_pid: grant.provider_process.pid as i64,
        peer_pid_mismatch: !grant.peer_process_matches_bound_provider(&attempt.peer_process),
        exit_status,
    };
    let _ = observation_sink
        .append_xcode_runtime_observation(
            agent_execution_id,
            XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::ShimInvocation(event)),
        )
        .await;
}

async fn record_host_executor_event(
    agent_execution_id: Option<AgentExecutionId>,
    event: XcodeHostExecutorEvent,
    observation_sink: &dyn crate::XcodeRuntimeObservationSink,
) {
    let Some(agent_execution_id) = agent_execution_id else {
        return;
    };
    let _ = observation_sink
        .append_xcode_runtime_observation(
            agent_execution_id,
            XcodeRuntimeObservationUpdate::XcodeHostExecutorEvent(event),
        )
        .await;
}

fn route_decision_label(decision: XcodeShimRouteDecision) -> &'static str {
    match decision {
        XcodeShimRouteDecision::HostExecutor => "host_executor",
        XcodeShimRouteDecision::XcrunPassthrough => "xcrun_passthrough",
        XcodeShimRouteDecision::Reject => "reject",
    }
}

fn skip_xcrun_scope_flag(args: &[String], idx: &mut usize) -> Result<bool, &'static str> {
    let token = args[*idx].as_str();
    if matches!(token, "--sdk" | "-sdk" | "--toolchain" | "-toolchain") {
        if args.get(*idx + 1).is_none() {
            return Err("p051_shim_xcrun_missing_flag_value");
        }
        *idx += 2;
        return Ok(true);
    }
    if token.starts_with("--sdk=") || token.starts_with("--toolchain=") {
        *idx += 1;
        return Ok(true);
    }
    Ok(false)
}

fn host_executor_invocation(
    invoked_tool: &str,
    args: &[String],
) -> Result<(String, Vec<String>), XcodeHostExecutorPlanError> {
    let invoked_tool = basename(invoked_tool);
    if is_host_executor_tool(&invoked_tool) {
        return Ok((invoked_tool, args.to_vec()));
    }
    if invoked_tool != "xcrun" {
        return Err(plan_error("p051_host_executor_not_allowed"));
    }
    let mut idx = 0usize;
    while idx < args.len() {
        if skip_xcrun_scope_flag(args, &mut idx).map_err(plan_error)? {
            continue;
        }
        let token = args[idx].as_str();
        if token == "--" || matches!(token, "--run" | "-r") {
            return host_executor_xcrun_tool(args, idx + 1, idx + 2);
        }
        if is_xcrun_non_consuming_flag(token) {
            idx += 1;
            continue;
        }
        if token.starts_with('-') {
            return Err(plan_error("p051_shim_xcrun_unknown_flag"));
        }
        return host_executor_xcrun_tool(args, idx, idx + 1);
    }
    Err(plan_error("p051_shim_xcrun_missing_mode"))
}

fn host_executor_xcrun_tool(
    args: &[String],
    tool_index: usize,
    argv_start: usize,
) -> Result<(String, Vec<String>), XcodeHostExecutorPlanError> {
    let Some(tool) = args.get(tool_index).map(|t| basename(t)) else {
        return Err(plan_error("p051_shim_xcrun_missing_mode"));
    };
    if !is_host_executor_tool(&tool) {
        return Err(plan_error("p051_host_executor_not_allowed"));
    }
    Ok((tool, args[argv_start..].to_vec()))
}

fn resolve_cwd_inside_workspace(
    cwd: &str,
    workspace_root: &str,
) -> Result<String, XcodeHostExecutorPlanError> {
    let workspace = normalize_path(Path::new(workspace_root));
    if workspace.as_os_str().is_empty() || !workspace.is_absolute() {
        return Err(plan_error("p051_host_executor_invalid_workspace_root"));
    }
    let requested = Path::new(cwd);
    let resolved = normalize_path(&if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        workspace.join(requested)
    });
    if resolved == workspace || resolved.starts_with(&workspace) {
        Ok(resolved.to_string_lossy().into_owned())
    } else {
        Err(plan_error("p051_host_executor_cwd_outside_workspace"))
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(value) => normalized.push(value),
        }
    }
    normalized
}

const HOST_EXECUTOR_ENV_ALLOWLIST: &[&str] = &[
    "ACTION", "ARCHS", "CONFIGURATION", "DEVELOPER_DIR", "DESTINATION", "ONLY_ACTIVE_ARCH",
    "PLATFORM_NAME", "SDKROOT", "SCHEME", "XCODE_XCCONFIG_FILE",
];

fn apply_host_executor_env_allowlist(
    provider_env: BTreeMap<String, String>,
) -> (BTreeMap<String, String>, Vec<String>, Vec<String>) {
    let (mut env, mut applied, mut dropped) = (BTreeMap::new(), Vec::new(), Vec::new());
    for (key, value) in provider_env {
        if HOST_EXECUTOR_ENV_ALLOWLIST.contains(&key.as_str()) {
            applied.push(key.clone());
            env.insert(key, value);
        } else {
            dropped.push(key);
        }
    }
    (env, applied, dropped)
}

fn rewrite_destination_to_simulator_id(
    args: &[String],
    simulator_candidates: &[XcodeHostExecutorSimulatorCandidate],
) -> Result<(Vec<String>, Option<String>), XcodeHostExecutorPlanError> {
    let Some(destination_index) = args.iter().position(|arg| arg == "-destination") else {
        return Ok((args.to_vec(), None));
    };
    let Some(destination) = args.get(destination_index + 1) else {
        return Err(plan_error("p051_host_executor_missing_destination"));
    };
    let existing_id = destination_value(destination, "id");
    let is_sim = destination_value(destination, "platform").is_some_and(|p| p.contains("Simulator"));
    if !is_sim || existing_id.is_some() {
        return Ok((args.to_vec(), existing_id));
    }
    let Some(name) = destination_value(destination, "name") else {
        return Ok((args.to_vec(), None));
    };
    let matches: Vec<_> = simulator_candidates.iter().filter(|c| c.name == name).collect();
    match matches.as_slice() {
        [] => Err(plan_error("p051_simulator_destination_not_found")),
        [candidate] => {
            let mut rewritten = args.to_vec();
            rewritten[destination_index + 1] =
                replace_or_append_destination_value(destination, "id", &candidate.udid);
            Ok((rewritten, Some(candidate.udid.clone())))
        }
        many => Err(XcodeHostExecutorPlanError {
            reason_code: "p051_simulator_destination_ambiguous".to_string(),
            candidate_simulator_ids: many.iter().map(|c| c.udid.clone()).collect(),
        }),
    }
}

fn destination_value(destination: &str, key: &str) -> Option<String> {
    destination.split(',').find_map(|part| {
        let (candidate_key, value) = part.split_once('=')?;
        (candidate_key.trim() == key).then(|| value.trim().to_string())
    })
}

fn replace_or_append_destination_value(destination: &str, key: &str, value: &str) -> String {
    let mut replaced = false;
    let mut parts: Vec<String> = destination
        .split(',')
        .map(|part| match part.split_once('=') {
            Some((k, _)) if k.trim() == key => {
                replaced = true;
                format!("{k}={value}")
            }
            _ => part.to_string(),
        })
        .collect();
    if !replaced {
        parts.push(format!("{key}={value}"));
    }
    parts.join(",")
}

fn classify_xcrun_tool(tool: &str) -> (XcodeShimRouteDecision, Option<String>) {
    if tool == "mcpbridge" {
        (XcodeShimRouteDecision::Reject, Some("p051_shim_mcpbridge_broker_only".to_string()))
    } else if is_host_executor_tool(tool) {
        (XcodeShimRouteDecision::HostExecutor, None)
    } else {
        (XcodeShimRouteDecision::XcrunPassthrough, None)
    }
}

fn evaluate_xcrun(args: &[String]) -> (XcodeShimRouteDecision, Option<String>) {
    let reject_xcrun = |reason: &str| (XcodeShimRouteDecision::Reject, Some(reason.to_string()));
    let mut idx = 0usize;
    while idx < args.len() {
        match skip_xcrun_scope_flag(args, &mut idx) {
            Ok(true) => continue,
            Err(reason) => return reject_xcrun(reason),
            Ok(false) => {}
        }
        let token = args[idx].as_str();
        if token == "--" {
            return args
                .get(idx + 1)
                .map(|tool| classify_xcrun_tool(&basename(tool)))
                .unwrap_or_else(|| reject_xcrun("p051_shim_xcrun_missing_mode"));
        }
        if token.starts_with("--show-sdk-") {
            return (XcodeShimRouteDecision::XcrunPassthrough, None);
        }
        if is_xcrun_non_consuming_flag(token) {
            idx += 1;
            if idx == args.len() {
                return (XcodeShimRouteDecision::XcrunPassthrough, None);
            }
            continue;
        }
        if matches!(token, "--find" | "-f") {
            let Some(tool) = args.get(idx + 1).map(|tool| basename(tool)) else {
                return reject_xcrun("p051_shim_xcrun_missing_find_tool");
            };
            return if is_guarded_tool(&tool) {
                reject_xcrun("p051_shim_xcrun_find_guarded_tool")
            } else {
                (XcodeShimRouteDecision::XcrunPassthrough, None)
            };
        }
        if matches!(token, "--run" | "-r") {
            return args
                .get(idx + 1)
                .map(|tool| classify_xcrun_tool(&basename(tool)))
                .unwrap_or_else(|| reject_xcrun("p051_shim_xcrun_missing_run_tool"));
        }
        if token.starts_with('-') {
            return reject_xcrun("p051_shim_xcrun_unknown_flag");
        }
        return classify_xcrun_tool(&basename(token));
    }
    reject_xcrun("p051_shim_xcrun_missing_mode")
}

fn is_guarded_tool(tool: &str) -> bool {
    matches!(tool, "xcodebuild" | "simctl" | "mcpbridge" | "xcrun")
}

fn is_xcrun_non_consuming_flag(token: &str) -> bool {
    matches!(
        token,
        "-l" | "--log" | "--verbose" | "--no-cache" | "--kill-cache" | "--help" | "-h" | "--version"
    )
}

fn is_host_executor_tool(tool: &str) -> bool {
    matches!(tool, "xcodebuild" | "simctl")
}

fn basename(token: &str) -> String {
    token.trim_matches('"').trim_matches('\'').rsplit('/').next().unwrap_or(token).to_string()
}

fn default_active_prompt_required() -> bool { true }

fn reject(reason_code: &str) -> XcodeShimDispatchAuthorization {
    XcodeShimDispatchAuthorization { allowed: false, reason_code: Some(reason_code.to_string()) }
}

fn plan_error(reason_code: impl Into<String>) -> XcodeHostExecutorPlanError {
    XcodeHostExecutorPlanError { reason_code: reason_code.into(), candidate_simulator_ids: Vec::new() }
}

fn sha256_hex(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn redact_vec(values: Vec<String>) -> Vec<String> {
    values.into_iter().map(|v| redact_sensitive_text(&v)).collect()
}

fn redact_opt(value: Option<String>) -> Option<String> {
    value.map(|v| redact_sensitive_text(&v))
}

fn redact_sensitive_text(input: &str) -> String {
    const MARKERS: &[&str] = &[
        "Bearer ", "xcode-lease-", "token=", "access_token=", "bearer_token=", "authorization=",
    ];
    MARKERS.iter().fold(input.to_string(), |acc, marker| redact_after_marker(&acc, marker, "<redacted>"))
}

fn redact_after_marker(input: &str, marker: &str, replacement: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(relative) = input[cursor..].find(marker) {
        let secret_start = cursor + relative + marker.len();
        output.push_str(&input[cursor..secret_start]);
        let secret_end = input[secret_start..]
            .char_indices()
            .find_map(|(off, ch)| {
                (ch.is_whitespace() || matches!(ch, '&' | ',' | '"' | '\'' | ']' | '}'))
                    .then_some(secret_start + off)
            })
            .unwrap_or(input.len());
        if secret_end > secret_start {
            output.push_str(replacement);
        }
        cursor = secret_end;
    }
    output.push_str(&input[cursor..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use domain::ids::AgentExecutionId;
    use domain::xcode_runtime::{XcodeRuntimeObservationUpdate, XcodeShimEvent, XcodeShimInvocationEvent};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_string()).collect()
    }

    #[derive(Default)]
    struct CapturingObservationSink {
        updates: Mutex<Vec<XcodeRuntimeObservationUpdate>>,
    }
    impl CapturingObservationSink {
        fn updates(&self) -> Vec<XcodeRuntimeObservationUpdate> {
            self.updates.lock().expect("updates poisoned").clone()
        }
        fn first_invocation(&self) -> XcodeShimInvocationEvent {
            match self.updates().into_iter().next().expect("missing update") {
                XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::ShimInvocation(e)) => e,
                other => panic!("expected shim invocation event, got {other:?}"),
            }
        }
    }
    #[async_trait]
    impl crate::XcodeRuntimeObservationSink for CapturingObservationSink {
        async fn append_xcode_runtime_observation(
            &self,
            _: AgentExecutionId,
            update: XcodeRuntimeObservationUpdate,
        ) -> anyhow::Result<()> {
            self.updates.lock().expect("updates poisoned").push(update);
            Ok(())
        }
    }

    fn provider_process() -> XcodeShimProcessBinding {
        XcodeShimProcessBinding {
            pid: 42,
            uid: 501,
            parent_pid: Some(7),
            ancestor_pids: Vec::new(),
            start_time_fingerprint: Some("started-at-123".into()),
            executable_fingerprint: Some("provider-sha256".into()),
        }
    }

    fn grant() -> XcodeShimDispatchGrant {
        XcodeShimDispatchGrant::new("token-a", "secret-a", "lease-a", provider_process(), 1_000, 2_000)
    }

    fn attempt() -> XcodeShimDispatchAttempt {
        XcodeShimDispatchAttempt {
            token_id: "token-a".into(),
            token_secret: "secret-a".into(),
            peer_process: provider_process(),
            now_epoch_ms: 1_500,
            active_prompt: true,
        }
    }

    fn host_input() -> XcodeHostExecutorPlanInput {
        XcodeHostExecutorPlanInput {
            invoked_tool: "xcodebuild".into(),
            args: args(&["-scheme", "Chainworks Forge", "-destination", "platform=iOS Simulator,name=iPhone 15", "test"]),
            cwd: "Chainworks Forge".into(),
            workspace_root: "/workspace/project".into(),
            provider_env: BTreeMap::from([
                ("SCHEME".into(), "Chainworks Forge".into()),
                ("CONFIGURATION".into(), "Debug".into()),
                ("HOME".into(), "/tmp/provider-home".into()),
                ("XCODE_XCCONFIG_FILE".into(), "/tmp/config.xcconfig".into()),
            ]),
            simulator_candidates: vec![XcodeHostExecutorSimulatorCandidate {
                name: "iPhone 15".into(),
                udid: "SIM-UUID-1".into(),
                runtime: Some("iOS 17.5".into()),
            }],
            toolchain_mapping_root: None,
        }
    }

    fn workspace_host_input(workspace: &tempfile::TempDir, sh_args: &[&str]) -> XcodeHostExecutorPlanInput {
        let mut input = host_input();
        input.cwd = ".".into();
        input.workspace_root = workspace.path().to_string_lossy().into_owned();
        input.args = args(sh_args);
        input
    }

    fn socket_req(token_id: &str, token_secret: &str, active_prompt: bool, plan_input: XcodeHostExecutorPlanInput) -> XcodeShimSocketDispatchRequest {
        XcodeShimSocketDispatchRequest {
            agent_execution_id: Some(AgentExecutionId::new()),
            operation_key: None,
            token_id: token_id.into(),
            token_secret: token_secret.into(),
            now_epoch_ms: 1_500,
            active_prompt,
            plan_input,
        }
    }

    fn process_config(tool_path: &str) -> XcodeHostExecutorProcessConfig {
        XcodeHostExecutorProcessConfig {
            tool_paths: BTreeMap::from([("xcodebuild".into(), tool_path.into())]),
            timeout: Duration::from_secs(5),
        }
    }

    #[cfg(unix)]
    fn live_peer_binding(credentials: XcodeShimPeerCredentials) -> XcodeShimProcessBinding {
        XcodeShimProcessBinding {
            pid: credentials.pid,
            uid: credentials.uid,
            parent_pid: Some(77),
            ancestor_pids: Vec::new(),
            start_time_fingerprint: Some("live-start".into()),
            executable_fingerprint: Some("live-executable".into()),
        }
    }

    #[cfg(unix)]
    fn forged_peer_payload(request: &XcodeShimSocketDispatchRequest, uid: u32) -> serde_json::Value {
        let mut payload = serde_json::to_value(request).unwrap();
        payload["peer_process"] = serde_json::json!({
            "pid": 999, "uid": uid, "parent_pid": 999,
            "start_time_fingerprint": "forged", "executable_fingerprint": "forged"
        });
        payload
    }

    #[cfg(unix)]
    async fn send_socket_json(client: UnixStream, payload: &serde_json::Value) -> XcodeShimDispatchOutcome {
        let (client_reader, mut client_writer) = client.into_split();
        client_writer.write_all(serde_json::to_string(payload).unwrap().as_bytes()).await.unwrap();
        client_writer.write_all(b"\n").await.unwrap();
        client_writer.shutdown().await.unwrap();
        let mut line = String::new();
        BufReader::new(client_reader).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).expect("response json")
    }

    #[cfg(unix)]
    struct StaticPeerInspector {
        expected_credentials: XcodeShimPeerCredentials,
        peer_process: XcodeShimProcessBinding,
    }
    #[cfg(unix)]
    impl XcodeShimProcessInspector for StaticPeerInspector {
        fn inspect_peer(&self, credentials: XcodeShimPeerCredentials) -> anyhow::Result<XcodeShimProcessBinding> {
            assert_eq!(credentials, self.expected_credentials);
            Ok(self.peer_process.clone())
        }
    }

    #[cfg(unix)]
    struct StaticGrantResolver {
        expected_token_id: String,
        resolved: Option<XcodeShimResolvedDispatch>,
    }
    #[cfg(unix)]
    #[async_trait]
    impl XcodeShimGrantResolver for StaticGrantResolver {
        async fn resolve_grant(&self, token_id: &str) -> anyhow::Result<XcodeShimResolvedDispatch> {
            if let Some(resolved) = &self.resolved {
                assert_eq!(token_id, self.expected_token_id);
                Ok(resolved.clone())
            } else {
                anyhow::bail!("xcode_shim_unknown_token_id")
            }
        }
    }

    #[test]
    fn routes_xcodebuild_and_simctl_to_host_executor() {
        for tool in ["xcodebuild", "/usr/bin/simctl"] {
            let policy = XcodeShimCommandPolicy::evaluate(tool, &args(&["list", "devices"]));
            assert_eq!(policy.decision, XcodeShimRouteDecision::HostExecutor);
            assert!(policy.reason_code.is_none() && policy.is_allowed());
        }
    }

    #[test]
    fn rejects_mcpbridge_as_broker_only() {
        for (tool, argv) in [
            ("mcpbridge", vec![]),
            ("xcrun", args(&["mcpbridge"])),
            ("xcrun", args(&["--run", "mcpbridge"])),
            ("xcrun", args(&["--", "mcpbridge"])),
        ] {
            let policy = XcodeShimCommandPolicy::evaluate(tool, &argv);
            assert_eq!((policy.decision, policy.reason_code.as_deref(), policy.is_allowed()), (XcodeShimRouteDecision::Reject, Some("p051_shim_mcpbridge_broker_only"), false));
        }
    }

    #[test]
    fn rejects_xcrun_find_for_guarded_tools() {
        for argv in [args(&["--find", "xcodebuild"]), args(&["-f", "/usr/bin/simctl"]), args(&["--find", "mcpbridge"])] {
            let policy = XcodeShimCommandPolicy::evaluate("xcrun", &argv);
            assert_eq!((policy.decision, policy.reason_code.as_deref()), (XcodeShimRouteDecision::Reject, Some("p051_shim_xcrun_find_guarded_tool")));
        }
    }

    #[test]
    fn rejects_unknown_xcrun_flags() {
        for argv in [args(&["--diagnose", "simctl", "list"]), args(&["--sdk", "iphonesimulator", "--unknown", "simctl"]), args(&["-unknown", "xcodebuild"])] {
            let policy = XcodeShimCommandPolicy::evaluate("xcrun", &argv);
            assert_eq!((policy.decision, policy.reason_code.as_deref()), (XcodeShimRouteDecision::Reject, Some("p051_shim_xcrun_unknown_flag")));
        }
    }

    #[test]
    fn allows_known_xcrun_modes() {
        use XcodeShimRouteDecision::{HostExecutor, XcrunPassthrough};
        for (argv, decision) in [
            (args(&["--sdk", "iphonesimulator", "simctl", "list", "devices"]), HostExecutor),
            (args(&["--toolchain=default", "--run", "swift", "--version"]), XcrunPassthrough),
            (args(&["--show-sdk-path", "--sdk", "iphoneos"]), XcrunPassthrough),
            (args(&["--show-sdk-platform-path", "--sdk", "iphoneos"]), XcrunPassthrough),
            (args(&["--find", "swift"]), XcrunPassthrough),
            (args(&["--", "swift", "--version"]), XcrunPassthrough),
            (args(&["--verbose", "--log", "simctl", "list", "devices"]), HostExecutor),
            (args(&["--no-cache", "--kill-cache", "xcodebuild", "-version"]), HostExecutor),
            (args(&["-l", "swift", "--version"]), XcrunPassthrough),
            (args(&["--help"]), XcrunPassthrough),
            (args(&["-h"]), XcrunPassthrough),
            (args(&["--version"]), XcrunPassthrough),
        ] {
            let policy = XcodeShimCommandPolicy::evaluate("xcrun", &argv);
            assert_eq!((policy.decision, policy.reason_code.as_deref()), (decision, None));
        }
    }

    #[test]
    fn host_executor_plan_enforces_cwd_env_and_simulator_uuid_rewrite() {
        let plan = XcodeHostExecutorPlan::build(host_input()).expect("host plan");
        assert_eq!((plan.tool.as_str(), plan.cwd.as_str()), ("xcodebuild", "/workspace/project/Chainworks Forge"));
        assert_eq!(plan.argv, args(&["-scheme", "Chainworks Forge", "-destination", "platform=iOS Simulator,name=iPhone 15,id=SIM-UUID-1", "test"]));
        assert_eq!(plan.selected_simulator_id.as_deref(), Some("SIM-UUID-1"));
        assert_eq!(plan.env_allowlist_applied, args(&["CONFIGURATION", "SCHEME", "XCODE_XCCONFIG_FILE"]));
        assert_eq!(plan.env_dropped_from_provider, args(&["HOME"]));
        assert_eq!(plan.env.get("SCHEME").map(String::as_str), Some("Chainworks Forge"));
        assert!(!plan.env.contains_key("HOME"));
    }

    #[test]
    fn host_executor_plan_rewrites_guarded_xcrun_invocations_to_host_tool() {
        for (xcrun_args, expected_tool, expected_argv) in [
            (args(&["--sdk", "iphonesimulator", "simctl", "list", "devices"]), "simctl", args(&["list", "devices"])),
            (args(&["--run", "xcodebuild", "-version"]), "xcodebuild", args(&["-version"])),
            (args(&["--", "/usr/bin/xcodebuild", "-showsdks"]), "xcodebuild", args(&["-showsdks"])),
        ] {
            let mut input = host_input();
            input.invoked_tool = "xcrun".into();
            input.args = xcrun_args;
            let plan = XcodeHostExecutorPlan::build(input).expect("host plan");
            assert_eq!((plan.tool.as_str(), plan.argv), (expected_tool, expected_argv));
        }
    }

    #[test]
    fn host_executor_plan_rejects_cwd_outside_workspace() {
        for cwd in ["../outside", "/tmp/outside"] {
            let mut input = host_input();
            input.cwd = cwd.into();
            assert_eq!(XcodeHostExecutorPlan::build(input).unwrap_err().reason_code, "p051_host_executor_cwd_outside_workspace");
        }
    }

    #[test]
    fn host_executor_plan_rejects_non_host_executor_policy() {
        let mut input = host_input();
        input.invoked_tool = "xcrun".into();
        input.args = args(&["--find", "swift"]);
        assert_eq!(XcodeHostExecutorPlan::build(input).unwrap_err().reason_code, "p051_host_executor_not_allowed");
    }

    #[test]
    fn host_executor_plan_reports_ambiguous_simulator_destinations() {
        let mut input = host_input();
        input.simulator_candidates.push(XcodeHostExecutorSimulatorCandidate {
            name: "iPhone 15".into(),
            udid: "SIM-UUID-2".into(),
            runtime: Some("iOS 18.0".into()),
        });
        let error = XcodeHostExecutorPlan::build(input).expect_err("ambiguous simulator");
        assert_eq!(error.reason_code, "p051_simulator_destination_ambiguous");
        assert_eq!(error.candidate_simulator_ids, args(&["SIM-UUID-1", "SIM-UUID-2"]));
    }

    #[tokio::test]
    async fn host_executor_process_captures_output_status_and_event() {
        let workspace = tempfile::tempdir().unwrap();
        let mut input = workspace_host_input(&workspace, &["-c", "printf host-stdout; printf host-stderr >&2; exit 7"]);
        input.provider_env = BTreeMap::from([("SCHEME".into(), "Chainworks Forge".into()), ("HOME".into(), "/tmp/provider-home".into())]);
        let output = XcodeHostExecutorPlan::build(input).unwrap().execute_process(&process_config("/bin/sh")).await.unwrap();
        assert_eq!((output.stdout.as_str(), output.stderr.as_str(), output.event.tool.as_str(), output.event.exit_status), ("host-stdout", "host-stderr", "xcodebuild", 7));
        assert_eq!(output.event.cwd, workspace.path().to_string_lossy().into_owned());
        assert_eq!((output.event.env_allowlist_applied, output.event.env_dropped_from_provider), (args(&["SCHEME"]), args(&["HOME"])));
        assert!(output.event.duration_ms >= 0);
    }

    #[tokio::test]
    async fn host_executor_process_reports_spawn_failure() {
        let workspace = tempfile::tempdir().unwrap();
        let plan = XcodeHostExecutorPlan::build(workspace_host_input(&workspace, &["-version"])).unwrap();
        assert_eq!(plan.execute_process(&process_config("/definitely/missing/xcodebuild")).await.unwrap_err().reason_code, "p051_host_executor_spawn_failed");
    }

    #[tokio::test]
    async fn host_executor_process_reports_timeout() {
        let workspace = tempfile::tempdir().unwrap();
        let plan = XcodeHostExecutorPlan::build(workspace_host_input(&workspace, &["-c", "sleep 5"])).unwrap();
        let mut config = process_config("/bin/sh");
        config.timeout = Duration::from_millis(10);
        assert_eq!(plan.execute_process(&config).await.unwrap_err().reason_code, "p051_host_executor_timeout");
    }

    #[tokio::test]
    async fn dispatch_executes_host_plan_and_persists_runtime_events() {
        let workspace = tempfile::tempdir().unwrap();
        let request = XcodeShimDispatchRequest {
            agent_execution_id: Some(AgentExecutionId::new()),
            grant: grant(),
            attempt: attempt(),
            plan_input: workspace_host_input(&workspace, &["-c", "printf dispatch-stdout; exit 3"]),
        };
        let sink = CapturingObservationSink::default();
        let outcome = dispatch_xcode_shim_request(request, &process_config("/bin/sh"), &sink).await;
        assert!(outcome.authorization.allowed);
        assert_eq!((outcome.exit_status, outcome.process_output.as_ref().map(|o| o.stdout.as_str())), (3, Some("dispatch-stdout")));
        let updates = sink.updates();
        assert_eq!(updates.len(), 2);
        let event = sink.first_invocation();
        assert_eq!((event.tool.as_str(), event.policy_decision.as_str(), event.policy_reason.as_str(), event.derived_peer_pid, event.claimed_provider_pid, event.peer_pid_mismatch, event.exit_status), ("xcodebuild", "host_executor", "host_executor", 42, 42, false, 3));
        match &updates[1] {
            XcodeRuntimeObservationUpdate::XcodeHostExecutorEvent(event) => {
                assert_eq!((event.tool.as_str(), event.exit_status, event.cwd.as_str()), ("xcodebuild", 3, workspace.path().to_string_lossy().as_ref()));
            }
            other => panic!("expected host executor event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_executes_allowed_xcrun_passthrough() {
        let workspace = tempfile::tempdir().unwrap();
        let helper_dir = tempfile::tempdir().unwrap();
        let helper_path = helper_dir.path().join("xcrun-helper");
        std::fs::write(&helper_path, "#!/bin/sh\nprintf passthrough-stdout\nprintf passthrough-stderr >&2\nexit 9\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let request = XcodeShimDispatchRequest {
            agent_execution_id: Some(AgentExecutionId::new()),
            grant: grant(),
            attempt: attempt(),
            plan_input: XcodeHostExecutorPlanInput {
                invoked_tool: "xcrun".into(),
                args: args(&["--sdk", "macosx", "--show-sdk-path"]),
                cwd: ".".into(),
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                provider_env: BTreeMap::from([("CHAINWORKS_SECRET".into(), "should-not-leak".into())]),
                simulator_candidates: Vec::new(),
                toolchain_mapping_root: None,
            },
        };
        let config = XcodeHostExecutorProcessConfig {
            tool_paths: BTreeMap::from([("xcrun".into(), helper_path.to_string_lossy().into_owned())]),
            timeout: Duration::from_secs(5),
        };
        let sink = CapturingObservationSink::default();
        let outcome = dispatch_xcode_shim_request(request, &config, &sink).await;
        assert!(outcome.authorization.allowed);
        assert_eq!((outcome.policy.decision, outcome.reason_code, outcome.exit_status, outcome.plan), (XcodeShimRouteDecision::XcrunPassthrough, None, 9, None));
        let output = outcome.process_output.expect("passthrough output");
        assert_eq!((output.event.tool.as_str(), output.stdout.as_str(), output.stderr.as_str()), ("xcrun", "passthrough-stdout", "passthrough-stderr"));
        assert!(output.event.env_dropped_from_provider.contains(&"CHAINWORKS_SECRET".to_string()));
        assert_eq!(sink.updates().len(), 1);
        let event = sink.first_invocation();
        assert_eq!((event.tool.as_str(), event.policy_decision.as_str(), event.policy_reason.as_str(), event.exit_status), ("xcrun", "xcrun_passthrough", "xcrun_passthrough", 9));
    }

    #[tokio::test]
    async fn dispatch_rejects_bad_token_before_host_process() {
        let mut att = attempt();
        att.token_secret = "wrong".into();
        let request = XcodeShimDispatchRequest {
            agent_execution_id: Some(AgentExecutionId::new()),
            grant: grant(),
            attempt: att,
            plan_input: host_input(),
        };
        let sink = CapturingObservationSink::default();
        let outcome = dispatch_xcode_shim_request(request, &process_config("/bin/sh"), &sink).await;
        assert!(!outcome.authorization.allowed && outcome.plan.is_none() && outcome.process_output.is_none());
        assert_eq!(outcome.reason_code.as_deref(), Some("p051_shim_token_mismatch"));
        assert_eq!(sink.updates().len(), 1);
        let event = sink.first_invocation();
        assert_eq!((event.policy_decision.as_str(), event.policy_reason.as_str(), event.exit_status), ("host_executor", "p051_shim_token_mismatch", 126));
    }

    #[tokio::test]
    async fn socket_dispatch_uses_server_derived_peer_process() {
        let workspace = tempfile::tempdir().unwrap();
        let request = socket_req("token-a", "secret-a", true, workspace_host_input(&workspace, &["-c", "printf socket-stdout; exit 4"]));
        let sink = Arc::new(CapturingObservationSink::default());
        #[cfg(unix)]
        {
            let (client, server) = UnixStream::pair().unwrap();
            let handler_sink = sink.clone();
            let handler = tokio::spawn(async move {
                handle_xcode_shim_unix_stream(server, grant(), provider_process(), &process_config("/bin/sh"), &*handler_sink).await
            });
            let response = send_socket_json(client, &forged_peer_payload(&request, 501)).await;
            let handler_outcome = handler.await.unwrap().unwrap();
            assert!(response.authorization.allowed);
            assert_eq!((response.exit_status, handler_outcome.exit_status, response.process_output.as_ref().map(|o| o.stdout.as_str())), (4, 4, Some("socket-stdout")));
        }
        assert_eq!(sink.updates().len(), 2);
        let event = sink.first_invocation();
        assert_eq!((event.derived_peer_pid, event.claimed_provider_pid, event.peer_pid_mismatch, event.exit_status), (42, 42, false, 4));
    }

    #[tokio::test]
    async fn socket_dispatch_can_derive_peer_process_from_unix_credentials() {
        let workspace = tempfile::tempdir().unwrap();
        let request = socket_req("token-live", "secret-live", true, workspace_host_input(&workspace, &["-c", "printf credential-stdout; exit 5"]));
        let sink = Arc::new(CapturingObservationSink::default());
        #[cfg(unix)]
        {
            let (client, server) = UnixStream::pair().unwrap();
            let credentials = xcode_shim_peer_credentials(&server).unwrap();
            assert!(credentials.pid > 0 && credentials.uid == unsafe { libc::getuid() });
            let peer_process = live_peer_binding(credentials);
            let live_grant = XcodeShimDispatchGrant::new("token-live", "secret-live", "lease-live", peer_process.clone(), 1_000, 2_000);
            let handler_sink = sink.clone();
            let handler = tokio::spawn(async move {
                let inspector = StaticPeerInspector { expected_credentials: credentials, peer_process };
                handle_xcode_shim_unix_stream_with_peer_credentials(server, live_grant, &process_config("/bin/sh"), &*handler_sink, &inspector).await
            });
            let response = send_socket_json(client, &forged_peer_payload(&request, 999)).await;
            let handler_outcome = handler.await.unwrap().unwrap();
            assert!(response.authorization.allowed);
            assert_eq!((response.exit_status, handler_outcome.exit_status, response.process_output.as_ref().map(|o| o.stdout.as_str())), (5, 5, Some("credential-stdout")));
        }
        assert_eq!(sink.updates().len(), 2);
        let event = sink.first_invocation();
        assert_eq!((event.policy_reason.as_str(), event.exit_status, event.peer_pid_mismatch), ("host_executor", 5, false));
    }

    #[tokio::test]
    async fn socket_dispatch_with_grant_resolver_overrides_client_active_prompt() {
        let workspace = tempfile::tempdir().unwrap();
        let request = socket_req("token-live", "secret-live", false, workspace_host_input(&workspace, &["-c", "printf resolver-stdout; exit 6"]));
        let sink = Arc::new(CapturingObservationSink::default());
        #[cfg(unix)]
        {
            let (client, server) = UnixStream::pair().unwrap();
            let credentials = xcode_shim_peer_credentials(&server).unwrap();
            let peer_process = live_peer_binding(credentials);
            let handler_sink = sink.clone();
            let handler = tokio::spawn(async move {
                let inspector = StaticPeerInspector { expected_credentials: credentials, peer_process: peer_process.clone() };
                let resolver = StaticGrantResolver {
                    expected_token_id: "token-live".into(),
                    resolved: Some(XcodeShimResolvedDispatch {
                        grant: XcodeShimDispatchGrant::new("token-live", "secret-live", "lease-live", peer_process, 1_000, 2_000),
                        active_prompt: true,
                    }),
                };
                handle_xcode_shim_unix_stream_with_grant_resolver(server, &process_config("/bin/sh"), &*handler_sink, &inspector, &resolver).await
            });
            let response = send_socket_json(client, &serde_json::to_value(&request).unwrap()).await;
            let handler_outcome = handler.await.unwrap().unwrap();
            assert!(response.authorization.allowed && response.exit_status == 6 && handler_outcome.exit_status == 6);
        }
        assert_eq!(sink.updates().len(), 2);
        let event = sink.first_invocation();
        assert_eq!((event.policy_reason.as_str(), event.exit_status), ("host_executor", 6));
    }

    #[tokio::test]
    async fn socket_dispatch_with_grant_resolver_rejects_unknown_token() {
        let request = socket_req("missing-token", "secret-live", true, host_input());
        let sink = Arc::new(CapturingObservationSink::default());
        #[cfg(unix)]
        {
            let (client, server) = UnixStream::pair().unwrap();
            let credentials = xcode_shim_peer_credentials(&server).unwrap();
            let handler_sink = sink.clone();
            let handler = tokio::spawn(async move {
                let inspector = StaticPeerInspector { expected_credentials: credentials, peer_process: provider_process() };
                let resolver = StaticGrantResolver { expected_token_id: String::new(), resolved: None };
                handle_xcode_shim_unix_stream_with_grant_resolver(server, &process_config("/bin/sh"), &*handler_sink, &inspector, &resolver).await
            });
            let (client_reader, mut client_writer) = client.into_split();
            client_writer.write_all(serde_json::to_string(&request).unwrap().as_bytes()).await.unwrap();
            client_writer.write_all(b"\n").await.unwrap();
            client_writer.shutdown().await.unwrap();
            drop(client_reader);
            assert!(handler.await.unwrap().unwrap_err().to_string().contains("xcode_shim_unknown_token_id"));
        }
        assert!(sink.updates().is_empty());
    }

    #[tokio::test]
    async fn socket_dispatch_response_redacts_token_bearing_surfaces() {
        let workspace = tempfile::tempdir().unwrap();
        let mut input = workspace_host_input(
            &workspace,
            &[
                "-c",
                "printf 'Bearer raw-stdout-token token=raw-stdout-query'; printf 'xcode-lease-raw-stderr-token authorization=raw-stderr-auth' >&2",
                "token=raw-argv-token",
            ],
        );
        input.provider_env.insert("SCHEME".into(), "token=raw-env-token".into());
        let request = socket_req("token-a", "secret-a", true, input);
        let sink = Arc::new(CapturingObservationSink::default());
        #[cfg(unix)]
        {
            let (client, server) = UnixStream::pair().unwrap();
            let handler_sink = sink.clone();
            let handler = tokio::spawn(async move {
                handle_xcode_shim_unix_stream(server, grant(), provider_process(), &process_config("/bin/sh"), &*handler_sink).await
            });
            let response = send_socket_json(client, &serde_json::to_value(&request).unwrap()).await;
            let handler_outcome = handler.await.unwrap().unwrap();
            let serialized = serde_json::to_string(&response).unwrap();
            assert_eq!(response, handler_outcome);
            for raw in ["raw-stdout-token", "raw-stdout-query", "raw-stderr-token", "raw-stderr-auth", "raw-argv-token", "raw-env-token"] {
                assert!(!serialized.contains(raw), "leaked {raw}");
            }
            for redacted in ["Bearer <redacted>", "token=<redacted>", "xcode-lease-<redacted>", "authorization=<redacted>"] {
                assert!(serialized.contains(redacted), "missing {redacted}");
            }
        }
        assert_eq!(sink.updates().len(), 2);
    }

    #[tokio::test]
    async fn socket_dispatch_rejects_server_derived_peer_mismatch() {
        let mut peer_process = provider_process();
        peer_process.pid = 43;
        let sink = CapturingObservationSink::default();
        let outcome = dispatch_xcode_shim_socket_request(
            socket_req("token-a", "secret-a", true, host_input()),
            grant(),
            peer_process,
            &process_config("/bin/sh"),
            &sink,
        )
        .await;
        assert!(!outcome.authorization.allowed && outcome.process_output.is_none());
        assert_eq!(outcome.reason_code.as_deref(), Some("p051_shim_peer_pid_mismatch"));
        assert_eq!(sink.updates().len(), 1);
        let event = sink.first_invocation();
        assert_eq!((event.derived_peer_pid, event.claimed_provider_pid, event.peer_pid_mismatch, event.policy_reason.as_str()), (43, 42, true, "p051_shim_peer_pid_mismatch"));
    }

    #[test]
    fn authorizes_bound_provider_process_during_active_prompt() {
        let authorization = grant().authorize(&attempt());
        assert!(authorization.allowed && authorization.reason_code.is_none());
        assert_eq!(grant().token_sha256.len(), 64);
        assert_ne!(grant().token_sha256, "secret-a");
    }

    #[cfg(unix)]
    #[test]
    fn live_process_inspection_populates_runtime_fingerprints() {
        let binding = inspect_xcode_shim_process_binding(std::process::id(), current_process_uid()).unwrap();
        assert_eq!((binding.pid, binding.uid), (std::process::id(), current_process_uid()));
        assert!(binding.parent_pid.is_some());
        assert_eq!(binding.start_time_fingerprint.as_ref().map(String::len), Some(64));
        assert_eq!(binding.executable_fingerprint.as_ref().map(String::len), Some(64));
    }

    #[test]
    fn authorizes_descendant_shim_process_during_active_prompt() {
        let mut att = attempt();
        att.peer_process.pid = 99;
        att.peer_process.parent_pid = Some(42);
        att.peer_process.ancestor_pids = vec![42, 7];
        att.peer_process.start_time_fingerprint = None;
        att.peer_process.executable_fingerprint = None;
        let authorization = grant().authorize(&att);
        assert!(authorization.allowed && authorization.reason_code.is_none());
    }

    #[test]
    fn rejects_stale_and_mismatched_shim_tokens() {
        let cases: &[(fn(&mut XcodeShimDispatchAttempt), &str)] = &[
            (|a| a.now_epoch_ms = 2_001, "p051_shim_token_stale"),
            (|a| a.token_secret = "wrong".into(), "p051_shim_token_mismatch"),
            (|a| a.token_id = "other".into(), "p051_shim_token_id_mismatch"),
        ];
        for (mutate, reason) in cases {
            let mut att = attempt();
            mutate(&mut att);
            let auth = grant().authorize(&att);
            assert!(!auth.allowed && auth.reason_code.as_deref() == Some(*reason));
        }
    }

    #[test]
    fn rejects_same_uid_replay_from_different_process() {
        let mut att = attempt();
        att.peer_process.pid = 43;
        let auth = grant().authorize(&att);
        assert!(!auth.allowed && auth.reason_code.as_deref() == Some("p051_shim_peer_pid_mismatch"));
    }

    #[test]
    fn rejects_forged_or_reused_process_identity() {
        let cases: &[(fn(&mut XcodeShimDispatchAttempt), &str)] = &[
            (|a| a.peer_process.parent_pid = Some(8), "p051_shim_process_tree_mismatch"),
            (|a| a.peer_process.start_time_fingerprint = Some("reused-pid".into()), "p051_shim_process_start_mismatch"),
            (|a| a.peer_process.executable_fingerprint = Some("other-binary".into()), "p051_shim_process_fingerprint_mismatch"),
        ];
        for (mutate, reason) in cases {
            let mut att = attempt();
            mutate(&mut att);
            let auth = grant().authorize(&att);
            assert!(!auth.allowed && auth.reason_code.as_deref() == Some(*reason));
        }
    }

    #[test]
    fn rejects_dispatch_outside_active_prompt_window() {
        let mut att = attempt();
        att.active_prompt = false;
        let auth = grant().authorize(&att);
        assert!(!auth.allowed && auth.reason_code.as_deref() == Some("p051_shim_no_active_prompt"));
    }
}
