use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const XCODE_RUNTIME_OBSERVATION_MAX_EVENTS: usize = 1000;
pub const XCODE_RUNTIME_OBSERVATION_MAX_BYTES: usize = 1024 * 1024;

fn default_observation_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeRuntimeObservation {
    #[serde(default = "default_observation_version")]
    pub version: u32,
    #[serde(default)]
    pub mcp_broker_observations: Vec<McpBrokerObservation>,
    #[serde(default)]
    pub xcode_shim_events: Vec<XcodeShimEvent>,
    #[serde(default)]
    pub xcode_host_executor_events: Vec<XcodeHostExecutorEvent>,
    #[serde(default)]
    pub storage: XcodeRuntimeObservationStorageStatus,
}

impl Default for XcodeRuntimeObservation {
    fn default() -> Self {
        Self {
            version: default_observation_version(),
            mcp_broker_observations: Vec::new(),
            xcode_shim_events: Vec::new(),
            xcode_host_executor_events: Vec::new(),
            storage: XcodeRuntimeObservationStorageStatus::default(),
        }
    }
}

impl XcodeRuntimeObservation {
    pub fn redacted_for_surface(mut self) -> Self {
        self.mcp_broker_observations
            .iter_mut()
            .for_each(McpBrokerObservation::redact);
        self.xcode_shim_events
            .iter_mut()
            .for_each(XcodeShimEvent::redact);
        self.xcode_host_executor_events
            .iter_mut()
            .for_each(XcodeHostExecutorEvent::redact);
        self
    }

    pub fn apply_update(&mut self, update: XcodeRuntimeObservationUpdate) {
        match update.redacted() {
            XcodeRuntimeObservationUpdate::McpBrokerObservation(observation) => {
                self.mcp_broker_observations.push(observation);
            }
            XcodeRuntimeObservationUpdate::XcodeShimEvent(event) => {
                self.xcode_shim_events.push(event);
            }
            XcodeRuntimeObservationUpdate::XcodeHostExecutorEvent(event) => {
                self.xcode_host_executor_events.push(event);
            }
            XcodeRuntimeObservationUpdate::McpBrokerStatusUpdate(update) => {
                self.mcp_broker_observations
                    .push(McpBrokerObservation::status_update(update));
            }
        }
    }

    pub fn record_corrupt_json_recovery(&mut self, quarantined_bytes: usize) {
        self.storage.corrupt_json_recovery_count += 1;
        self.storage.corrupt_json_quarantined_bytes += quarantined_bytes;
    }

    pub fn apply_default_storage_bounds(&mut self) -> serde_json::Result<()> {
        self.apply_storage_bounds(
            XCODE_RUNTIME_OBSERVATION_MAX_EVENTS,
            XCODE_RUNTIME_OBSERVATION_MAX_BYTES,
        )
    }

    pub fn total_event_count(&self) -> usize {
        self.mcp_broker_observations.len()
            + self.xcode_shim_events.len()
            + self.xcode_host_executor_events.len()
    }

    fn apply_storage_bounds(
        &mut self,
        max_events: usize,
        max_bytes: usize,
    ) -> serde_json::Result<()> {
        self.storage.max_events = max_events;
        self.storage.max_bytes = max_bytes;
        while self.total_event_count() > max_events && self.drop_oldest_event() {}
        while serde_json::to_string(self)?.len() > max_bytes && self.drop_oldest_event() {}
        Ok(())
    }

    fn drop_oldest_event(&mut self) -> bool {
        if !self.mcp_broker_observations.is_empty() {
            self.mcp_broker_observations.remove(0);
            self.storage.mcp_broker_observations_dropped += 1;
        } else if !self.xcode_shim_events.is_empty() {
            self.xcode_shim_events.remove(0);
            self.storage.xcode_shim_events_dropped += 1;
        } else if !self.xcode_host_executor_events.is_empty() {
            self.xcode_host_executor_events.remove(0);
            self.storage.xcode_host_executor_events_dropped += 1;
        } else {
            return false;
        }

        self.storage.truncated = true;
        self.storage.total_events_dropped += 1;
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeRuntimeObservationStorageStatus {
    pub max_events: usize,
    pub max_bytes: usize,
    pub truncated: bool,
    pub total_events_dropped: usize,
    pub mcp_broker_observations_dropped: usize,
    pub xcode_shim_events_dropped: usize,
    pub xcode_host_executor_events_dropped: usize,
    pub corrupt_json_recovery_count: usize,
    pub corrupt_json_quarantined_bytes: usize,
}

impl Default for XcodeRuntimeObservationStorageStatus {
    fn default() -> Self {
        Self {
            max_events: XCODE_RUNTIME_OBSERVATION_MAX_EVENTS,
            max_bytes: XCODE_RUNTIME_OBSERVATION_MAX_BYTES,
            truncated: false,
            total_events_dropped: 0,
            mcp_broker_observations_dropped: 0,
            xcode_shim_events_dropped: 0,
            xcode_host_executor_events_dropped: 0,
            corrupt_json_recovery_count: 0,
            corrupt_json_quarantined_bytes: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XcodeRuntimeFailureClass {
    ProviderHttpMcpUnsupported,
    XcodeMcpRegistryStaleStdio,
    XcodeMcpRegistryAmbiguous,
    HostEnvUnavailable,
    PoolPidDrift,
    XcodeMcpCapacityExhausted,
    XcodeMcpInitializeTimeout,
    XcodeMcpActionRequired,
    XcodeMcpFirstConnectTimeout,
    XcodeShimNoActivePrompt,
    SimulatorDestinationAmbiguous,
    XcodeBuildConcurrencyContention,
    XcodeTargetNotFound,
    XcodeTargetAmbiguous,
    PerLeaseBackend,
    BrokerInfrastructure,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeSimulatorSelection {
    pub mode: String,
    pub simulator_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpBrokerObservation {
    pub source: String,
    pub backend_start_disposition: String,
    pub pool_id: Option<String>,
    pub lease_id: Option<String>,
    pub xcode_pid: Option<String>,
    pub backend_process_id: Option<i64>,
    pub http_endpoint: Option<String>,
    pub xcode_home_disposition: Option<String>,
    pub xcode_tmpdir_disposition: Option<String>,
    pub simulator_selection: Option<XcodeSimulatorSelection>,
    pub sibling_leases_at_spawn: Option<i64>,
    pub backend_initialize_wait_ms: Option<i64>,
    pub backend_startup_latency_ms: Option<i64>,
    pub http_session_startup_latency_ms: Option<i64>,
    pub backend_failure_class: Option<XcodeRuntimeFailureClass>,
    pub originating_execution_id: Option<String>,
    pub prompt_cycle_index: Option<i64>,
    pub status_update: Option<String>,
}

impl McpBrokerObservation {
    pub fn status_update(update: McpBrokerStatusUpdate) -> Self {
        Self {
            source: "xcode_mcp_broker".into(),
            backend_start_disposition: "status_update".into(),
            lease_id: Some(update.lease_id),
            backend_failure_class: Some(update.backend_failure_class),
            status_update: Some(update.status_update),
            ..Self::default()
        }
    }

    fn redact(&mut self) {
        redact_opt(&mut self.http_endpoint);
        redact_opt(&mut self.status_update);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpBrokerStatusUpdate {
    pub lease_id: String,
    pub backend_failure_class: XcodeRuntimeFailureClass,
    pub status_update: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum XcodeShimEvent {
    ShimRuntimeAttached(XcodeShimRuntimeAttachedEvent),
    ShimInvocation(XcodeShimInvocationEvent),
    Warning(XcodeShimWarningEvent),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeShimRuntimeAttachedEvent {
    pub ts: DateTime<Utc>,
    pub source: String,
    pub reason: String,
    pub lease_id: String,
    pub shim_dir: String,
    pub socket_path: String,
    pub workspace_root: String,
    pub agent_execution_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeShimInvocationEvent {
    pub ts: DateTime<Utc>,
    pub tool: String,
    pub via_xcrun: bool,
    #[serde(default)]
    pub argv: Vec<String>,
    pub cwd: String,
    pub policy_decision: String,
    pub policy_reason: String,
    pub derived_peer_pid: i64,
    pub derived_peer_uid: i64,
    pub claimed_provider_pid: i64,
    pub peer_pid_mismatch: bool,
    pub exit_status: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeShimWarningEvent {
    pub ts: DateTime<Utc>,
    pub policy_reason: String,
    pub source_field: String,
    pub matched_substring: String,
    pub excerpt: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcodeHostExecutorEvent {
    pub ts: DateTime<Utc>,
    pub tool: String,
    #[serde(default)]
    pub argv: Vec<String>,
    pub cwd: String,
    pub host_env_disposition: String,
    #[serde(default)]
    pub env_allowlist_applied: Vec<String>,
    #[serde(default)]
    pub env_dropped_from_provider: Vec<String>,
    pub selected_simulator_id: Option<String>,
    pub exit_status: i64,
    pub duration_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum XcodeRuntimeObservationUpdate {
    McpBrokerObservation(McpBrokerObservation),
    XcodeShimEvent(XcodeShimEvent),
    XcodeHostExecutorEvent(XcodeHostExecutorEvent),
    McpBrokerStatusUpdate(McpBrokerStatusUpdate),
}

impl XcodeShimEvent {
    fn redact(&mut self) {
        match self {
            Self::ShimInvocation(e) => {
                redact_slice(&mut e.argv);
                redact_in_place(&mut e.cwd);
                redact_in_place(&mut e.policy_reason);
            }
            Self::ShimRuntimeAttached(e) => {
                redact_in_place(&mut e.shim_dir);
                redact_in_place(&mut e.socket_path);
                redact_in_place(&mut e.workspace_root);
            }
            Self::Warning(e) => {
                redact_in_place(&mut e.matched_substring);
                redact_in_place(&mut e.excerpt);
            }
        }
    }
}

impl XcodeHostExecutorEvent {
    fn redact(&mut self) {
        redact_slice(&mut self.argv);
        redact_in_place(&mut self.cwd);
    }
}

impl XcodeRuntimeObservationUpdate {
    fn redacted(mut self) -> Self {
        match &mut self {
            Self::McpBrokerObservation(o) => o.redact(),
            Self::XcodeShimEvent(e) => e.redact(),
            Self::XcodeHostExecutorEvent(e) => e.redact(),
            Self::McpBrokerStatusUpdate(u) => redact_in_place(&mut u.status_update),
        }
        self
    }
}

fn redact_in_place(s: &mut String) {
    *s = redact_sensitive_text(s);
}
fn redact_opt(s: &mut Option<String>) {
    if let Some(v) = s {
        redact_in_place(v);
    }
}
fn redact_slice(v: &mut [String]) {
    v.iter_mut().for_each(redact_in_place);
}

fn redact_sensitive_text(input: &str) -> String {
    const MARKERS: &[&str] = &[
        "Bearer ",
        "xcode-lease-",
        "token=",
        "access_token=",
        "bearer_token=",
        "authorization=",
    ];
    MARKERS.iter().fold(input.to_string(), |acc, m| {
        redact_after_marker(&acc, m, "<redacted>")
    })
}

fn redact_after_marker(input: &str, marker: &str, replacement: &str) -> String {
    let (lower, m_lower) = (input.to_ascii_lowercase(), marker.to_ascii_lowercase());
    let (mut out, mut cursor) = (String::with_capacity(input.len()), 0);
    while let Some(rel) = lower[cursor..].find(&m_lower) {
        let secret_start = cursor + rel + marker.len();
        out.push_str(&input[cursor..secret_start]);
        let secret_end = input[secret_start..]
            .char_indices()
            .find_map(|(o, ch)| {
                (ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ']' | '}' | '&'))
                    .then_some(secret_start + o)
            })
            .unwrap_or(input.len());
        if secret_end > secret_start {
            out.push_str(replacement);
        }
        cursor = secret_end;
    }
    out.push_str(&input[cursor..]);
    out
}
