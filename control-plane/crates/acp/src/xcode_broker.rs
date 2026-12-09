use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use async_trait::async_trait;
use chrono::Utc;
use domain::ids::{AgentExecutionId, RunId};
use domain::xcode_runtime::{
    McpBrokerObservation, XcodeRuntimeFailureClass, XcodeRuntimeObservationUpdate,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Notify};
use tracing::{error, warn};
use uuid::Uuid;

use crate::manager::{BrokeredXcodeLeaseAttachment, XcodeBrokerLeaseAttacher};
use crate::xcode_headless_runtime::HeadlessRuntime;
use crate::{
    AcpMcpServerPayload, ExecutionRequest, NoopXcodeRuntimeObservationSink,
    ResolvedMcpServerTransport, XcodeRuntimeObservationSink,
};

const XCODE_MCP_SLOW_REQUEST_AFTER: Duration = Duration::from_secs(5);
const XCODE_MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const XCODE_MCP_FIRST_CONNECT_TIMEOUT: Duration = Duration::from_secs(12 * 60);
const XCODE_MCP_ACTIVE_LEASE_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug)]
pub struct XcodeMcpBridgePoolConfig {
    pub pool_id: String,
    pub base_url: String,
    pub max_active_leases: usize,
    pub max_queued_leases: usize,
    pub queue_timeout: Duration,
    pub spawn_init_timeout: Duration,
    pub first_connect_timeout: Duration,
    pub broker_disabled: bool,
    pub tool_allowlists_by_hash: BTreeMap<String, BTreeSet<String>>,
}

impl Default for XcodeMcpBridgePoolConfig {
    fn default() -> Self {
        Self {
            pool_id: "local-xcode-mcp-pool".to_string(),
            base_url: "http://127.0.0.1:0/xcode-mcp".to_string(),
            max_active_leases: 8,
            max_queued_leases: 16,
            queue_timeout: Duration::from_secs(45),
            spawn_init_timeout: XCODE_MCP_REQUEST_TIMEOUT,
            first_connect_timeout: XCODE_MCP_FIRST_CONNECT_TIMEOUT,
            broker_disabled: false,
            tool_allowlists_by_hash: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XcodeMcpLeaseState {
    Reserved,
    Active,
    Closing,
}

#[derive(Clone, Debug)]
struct LeaseRecord {
    run_id: RunId,
    agent_execution_id: Option<AgentExecutionId>,
    endpoint: String,
    authorization_hash: String,
    state: XcodeMcpLeaseState,
    last_activity_at: Instant,
    first_connect_deadline: Instant,
    mcp_policy: BrokerMcpPolicy,
    headless_binding: Option<HeadlessLeaseBinding>,
}

#[derive(Clone, Debug)]
struct HeadlessLeaseBinding {
    digest: String,
    session_generation_id: Option<String>,
    runtime_id: String,
}

#[derive(Default)]
struct XcodeMcpBridgePoolState {
    leases: HashMap<String, LeaseRecord>,
    health_last_state: Option<XcodeBrokerHealthState>,
    health_last_transition_at: String,
    helper_cleanup_reaped_leases_total: u64,
}

pub struct XcodeMcpBridgePool {
    config: XcodeMcpBridgePoolConfig,
    state: Mutex<XcodeMcpBridgePoolState>,
    queued_leases: AtomicUsize,
    queue_notify: Notify,
    observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
    backend: Option<Arc<dyn XcodeMcpBackend>>,
    observation_persistence_failures: AtomicU64,
    headless_runtime: Option<Arc<HeadlessRuntime>>,
    journal_authority_failure: Option<crate::xcode_coordinator::CoordinatorError>,
}

struct HeadlessMcpBackend(Arc<HeadlessRuntime>);

#[async_trait]
impl XcodeMcpBackend for HeadlessMcpBackend {
    async fn forward_json_rpc(
        &self,
        context: XcodeMcpBackendRequestContext,
        request: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let invocation = context
            .agent_execution_id
            .ok_or_else(|| anyhow::anyhow!("headless_invocation_required"))?;
        self.0.forward(invocation, request).await
    }

    fn manages_request_timeout(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XcodeBrokerHealthState {
    Disabled,
    Healthy,
    Degraded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeBrokerHealthSnapshot {
    pub state: XcodeBrokerHealthState,
    pub reason_code: String,
    pub can_acquire_new_xcode_leases: bool,
    pub active_lease_count: usize,
    pub initialize_queue_depth: usize,
    pub last_transition_at: String,
    pub operator_message: String,
    pub pool_id: String,
    pub active_leases: usize,
    pub queued_leases: usize,
    pub max_active_leases: usize,
    pub max_queued_leases: usize,
    pub broker_disabled: bool,
    pub backend_available: bool,
    pub observation_persistence_failures: u64,
    pub stale_lease_count: usize,
    pub backend_session_count: usize,
    pub helper_cleanup_reaped_leases_total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XcodeBrokerHttpRouteState {
    Activated,
    AlreadyActive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XcodeMcpBackendRequestContext {
    pub run_id: RunId,
    pub lease_id: String,
    pub endpoint: String,
    pub agent_execution_id: Option<AgentExecutionId>,
}

#[async_trait]
pub trait XcodeMcpBackend: Send + Sync {
    async fn forward_json_rpc(
        &self,
        context: XcodeMcpBackendRequestContext,
        request: serde_json::Value,
    ) -> Result<serde_json::Value>;

    async fn backend_process_id(&self, _lease_id: &str) -> Option<i64> {
        None
    }

    fn manages_request_timeout(&self) -> bool {
        false
    }

    async fn release_lease(&self, _lease_id: &str) -> Result<()> {
        Ok(())
    }

    async fn active_backend_session_count(&self) -> Option<usize> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokerMcpPolicyDecision {
    Allow,
    Deny { reason: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrokerMcpPolicy {
    allowlist_hash: Option<String>,
    allowed_tools: Option<BTreeSet<String>>,
}

impl BrokerMcpPolicy {
    pub fn from_intent(
        intent: &crate::BrokeredXcodeMcpIntent,
        allowlists_by_hash: &BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        let allowlist_hash = intent.resolved_tool_allowlist_hash.clone();
        let allowed_tools = allowlist_hash
            .as_deref()
            .map(|hash| allowlists_by_hash.get(hash).cloned().unwrap_or_default());
        Self {
            allowlist_hash,
            allowed_tools,
        }
    }

    pub fn allow_all() -> Self {
        Self::default()
    }

    pub fn filter_tools_list(&self, mut result: serde_json::Value) -> serde_json::Value {
        let Some(allowed_tools) = &self.allowed_tools else {
            return result;
        };
        let Some(tools) = result
            .get_mut("tools")
            .and_then(|tools| tools.as_array_mut())
        else {
            return result;
        };
        tools.retain(|tool| {
            tool.get("name")
                .and_then(|name| name.as_str())
                .is_some_and(|name| allowed_tools.contains(name))
        });
        result
    }

    pub fn authorize_tools_call(&self, tool_name: &str) -> BrokerMcpPolicyDecision {
        let Some(allowed_tools) = &self.allowed_tools else {
            return BrokerMcpPolicyDecision::Allow;
        };
        if allowed_tools.contains(tool_name) {
            BrokerMcpPolicyDecision::Allow
        } else {
            BrokerMcpPolicyDecision::Deny {
                reason: format!(
                    "tool '{tool_name}' is not in broker allowlist {}",
                    self.allowlist_hash
                        .as_deref()
                        .unwrap_or("<missing-allowlist-hash>")
                ),
            }
        }
    }
}

struct QueueLeasePermit<'a> {
    queued_leases: &'a AtomicUsize,
    lease_count: usize,
}

impl Drop for QueueLeasePermit<'_> {
    fn drop(&mut self) {
        self.queued_leases
            .fetch_sub(self.lease_count, Ordering::AcqRel);
    }
}

impl XcodeMcpBridgePool {
    /// Production admission uses committed headless authority, never the IDE resolver.
    pub fn new_with_headless_runtime(
        config: XcodeMcpBridgePoolConfig,
        observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
        runtime: Arc<HeadlessRuntime>,
    ) -> Self {
        let mut pool = Self::new_with_sink_and_backend(
            config,
            observation_sink,
            Arc::new(HeadlessMcpBackend(runtime.clone())),
        );
        pool.headless_runtime = Some(runtime);
        pool
    }

    pub fn new(config: XcodeMcpBridgePoolConfig) -> Self {
        Self::new_with_sink(config, Arc::new(NoopXcodeRuntimeObservationSink))
    }

    pub fn new_with_sink(
        config: XcodeMcpBridgePoolConfig,
        observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
    ) -> Self {
        Self::new_with_optional_backend(config, observation_sink, None)
    }

    pub fn new_with_sink_and_backend(
        config: XcodeMcpBridgePoolConfig,
        observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
        backend: Arc<dyn XcodeMcpBackend>,
    ) -> Self {
        Self::new_with_optional_backend(config, observation_sink, Some(backend))
    }

    fn new_with_optional_backend(
        config: XcodeMcpBridgePoolConfig,
        observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
        backend: Option<Arc<dyn XcodeMcpBackend>>,
    ) -> Self {
        Self {
            config,
            state: Mutex::new(XcodeMcpBridgePoolState {
                ..XcodeMcpBridgePoolState::default()
            }),
            queued_leases: AtomicUsize::new(0),
            queue_notify: Notify::new(),
            observation_sink,
            backend,
            observation_persistence_failures: AtomicU64::new(0),
            headless_runtime: None,
            journal_authority_failure: None,
        }
    }

    /// A startup authority error is an admission hold, not an environment flag.
    /// Keep the bounded typed cause; never retain raw database paths or I/O text.
    pub fn with_journal_authority_failure(
        mut self,
        reason: crate::xcode_coordinator::CoordinatorError,
    ) -> Self {
        self.journal_authority_failure = Some(reason);
        self
    }

    pub fn journal_authority_failure(&self) -> Option<&crate::xcode_coordinator::CoordinatorError> {
        self.journal_authority_failure.as_ref()
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    pub fn has_tool_allowlist_hash(&self, hash: &str) -> bool {
        self.config.tool_allowlists_by_hash.contains_key(hash)
    }

    pub async fn active_lease_count(&self) -> usize {
        self.state.lock().await.leases.len()
    }

    pub fn queued_lease_count(&self) -> usize {
        self.queued_leases.load(Ordering::Acquire)
    }

    pub async fn lease_state(&self, lease_id: &str) -> Option<XcodeMcpLeaseState> {
        self.state
            .lock()
            .await
            .leases
            .get(lease_id)
            .map(|lease| lease.state)
    }

    pub async fn health_snapshot(&self) -> XcodeBrokerHealthSnapshot {
        let backend_session_count = match self.backend.as_ref() {
            Some(backend) => backend.active_backend_session_count().await.unwrap_or(0),
            None => 0,
        };
        let mut state_guard = self.state.lock().await;
        let active_leases = state_guard.leases.len();
        let now = Instant::now();
        let stale_lease_count = state_guard
            .leases
            .values()
            .filter(|lease| {
                lease.state == XcodeMcpLeaseState::Active
                    && now.duration_since(lease.last_activity_at)
                        >= XCODE_MCP_ACTIVE_LEASE_IDLE_TIMEOUT
            })
            .count();
        let queued_leases = self.queued_lease_count();
        let broker_disabled = self.broker_disabled();
        let backend_available = self.has_backend();
        let observation_persistence_failures = self
            .observation_persistence_failures
            .load(Ordering::Acquire);
        let state = if broker_disabled {
            XcodeBrokerHealthState::Disabled
        } else if !backend_available {
            XcodeBrokerHealthState::Failed
        } else if stale_lease_count > 0 {
            XcodeBrokerHealthState::Degraded
        } else if queued_leases > 0 || active_leases >= self.config.max_active_leases {
            XcodeBrokerHealthState::Degraded
        } else if observation_persistence_failures > 0 {
            XcodeBrokerHealthState::Degraded
        } else {
            XcodeBrokerHealthState::Healthy
        };
        if state_guard.health_last_state != Some(state)
            || state_guard.health_last_transition_at.is_empty()
        {
            state_guard.health_last_state = Some(state);
            state_guard.health_last_transition_at = Utc::now().to_rfc3339();
        }
        let last_transition_at = state_guard.health_last_transition_at.clone();
        let (reason_code, operator_message) = xcode_broker_health_reason(
            state,
            broker_disabled,
            backend_available,
            active_leases,
            stale_lease_count,
            queued_leases,
            self.config.max_active_leases,
            observation_persistence_failures,
        );
        let (reason_code, operator_message) = if self.journal_authority_failure.is_some() {
            let (code, message) = self.disabled_reason();
            (code.to_owned(), message)
        } else {
            (reason_code, operator_message)
        };
        let can_acquire_new_xcode_leases = state == XcodeBrokerHealthState::Healthy;

        XcodeBrokerHealthSnapshot {
            state,
            reason_code,
            can_acquire_new_xcode_leases,
            active_lease_count: active_leases,
            initialize_queue_depth: queued_leases,
            last_transition_at,
            operator_message,
            pool_id: self.config.pool_id.clone(),
            active_leases,
            queued_leases,
            max_active_leases: self.config.max_active_leases,
            max_queued_leases: self.config.max_queued_leases,
            broker_disabled,
            backend_available,
            observation_persistence_failures,
            stale_lease_count,
            backend_session_count,
            helper_cleanup_reaped_leases_total: state_guard.helper_cleanup_reaped_leases_total,
        }
    }

    pub async fn authorize_and_mark_lease_active(
        &self,
        lease_id: &str,
        authorization_header: Option<&str>,
    ) -> Result<XcodeBrokerHttpRouteState> {
        let Some(actual_hash) = authorization_hash_from_header(authorization_header) else {
            bail!("xcode_mcp_unauthorized: unauthorized");
        };

        let (agent_execution_id, observation, route_state) = {
            let mut state = self.state.lock().await;
            let sibling_leases = state.leases.len().saturating_sub(1) as i64;
            let Some(lease) = state.leases.get_mut(lease_id) else {
                bail!("xcode_mcp_unauthorized: unauthorized");
            };
            // SEC-P079-LOW-001: constant-time hash comparison to avoid timing side channels.
            let hash_match: bool = lease
                .authorization_hash
                .as_bytes()
                .ct_eq(actual_hash.as_bytes())
                .into();
            if !hash_match {
                bail!("xcode_mcp_unauthorized: unauthorized");
            }
            if lease.state == XcodeMcpLeaseState::Closing {
                bail!("xcode_mcp_unauthorized: unauthorized");
            }
            if self.broker_disabled() {
                bail!("xcode_mcp_broker_disabled: {}", self.disabled_reason().1);
            }
            if lease.state == XcodeMcpLeaseState::Active {
                lease.last_activity_at = Instant::now();
                return Ok(XcodeBrokerHttpRouteState::AlreadyActive);
            }
            lease.state = XcodeMcpLeaseState::Active;
            lease.last_activity_at = Instant::now();
            (
                lease.agent_execution_id,
                self.lease_observation(
                    lease_id.to_string(),
                    lease.endpoint.clone(),
                    lease.agent_execution_id,
                    "lease_active",
                    None,
                    format!(
                        "Activated brokered Xcode MCP lease '{lease_id}' after first HTTP connect"
                    ),
                    Some(sibling_leases),
                ),
                XcodeBrokerHttpRouteState::Activated,
            )
        };

        self.record_observation(agent_execution_id, observation)
            .await;
        Ok(route_state)
    }

    pub async fn authorize_json_rpc_request(
        &self,
        lease_id: &str,
        request: &serde_json::Value,
    ) -> Result<()> {
        if request.get("method").and_then(|value| value.as_str()) != Some("tools/call") {
            return Ok(());
        }
        let tool_name = request
            .get("params")
            .and_then(|params| params.get("name").or_else(|| params.get("toolName")))
            .and_then(|name| name.as_str())
            .unwrap_or("");
        if tool_name.is_empty() {
            bail!("xcode_mcp_tool_denied: tools/call request is missing params.name");
        }

        let (agent_execution_id, endpoint, policy) = {
            let state = self.state.lock().await;
            let Some(lease) = state.leases.get(lease_id) else {
                bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is not available");
            };
            (
                lease.agent_execution_id,
                lease.endpoint.clone(),
                lease.mcp_policy.clone(),
            )
        };

        match policy.authorize_tools_call(tool_name) {
            BrokerMcpPolicyDecision::Allow => Ok(()),
            BrokerMcpPolicyDecision::Deny { reason } => {
                let observation = self.lease_observation(
                    lease_id.to_string(),
                    endpoint,
                    agent_execution_id,
                    "tool_call_denied",
                    None,
                    format!("Denied brokered Xcode MCP tools/call for '{tool_name}': {reason}"),
                    None,
                );
                self.record_observation(agent_execution_id, observation)
                    .await;
                bail!("xcode_mcp_tool_denied: {reason}");
            }
        }
    }

    pub async fn filter_tools_list_result(
        &self,
        lease_id: &str,
        result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let policy = {
            let state = self.state.lock().await;
            let Some(lease) = state.leases.get(lease_id) else {
                bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is not available");
            };
            lease.mcp_policy.clone()
        };
        Ok(policy.filter_tools_list(result))
    }

    pub async fn forward_json_rpc_request(
        &self,
        lease_id: &str,
        request: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let Some(backend) = self.backend.clone() else {
            bail!("xcode_mcp_backend_unavailable: backend process routing is not yet attached");
        };
        let context = {
            let mut state = self.state.lock().await;
            let Some(lease) = state.leases.get_mut(lease_id) else {
                bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is not available");
            };
            lease.last_activity_at = Instant::now();
            XcodeMcpBackendRequestContext {
                run_id: lease.run_id,
                lease_id: lease_id.to_string(),
                endpoint: lease.endpoint.clone(),
                agent_execution_id: lease.agent_execution_id,
            }
        };
        let method = request
            .get("method")
            .and_then(|method| method.as_str())
            .map(str::to_string);
        let response = self
            .forward_backend_json_rpc_request(backend, context, request, method.as_deref())
            .await?;
        if method.as_deref() == Some("tools/list") {
            self.filter_tools_list_response(lease_id, response).await
        } else {
            Ok(response)
        }
    }

    async fn forward_backend_json_rpc_request(
        &self,
        backend: Arc<dyn XcodeMcpBackend>,
        context: XcodeMcpBackendRequestContext,
        request: serde_json::Value,
        method: Option<&str>,
    ) -> Result<serde_json::Value> {
        let method = method
            .filter(|method| !method.is_empty())
            .unwrap_or("<missing-method>")
            .to_string();
        let started = Instant::now();
        let backend_manages_request_timeout = backend.manages_request_timeout();
        let response_fut = backend.forward_json_rpc(context.clone(), request);
        tokio::pin!(response_fut);
        let response = if backend_manages_request_timeout {
            tokio::select! {
                response = &mut response_fut => response,
                _ = tokio::time::sleep(XCODE_MCP_SLOW_REQUEST_AFTER) => {
                    let wait_ms = started.elapsed().as_millis() as i64;
                    let backend_process_id = backend.backend_process_id(&context.lease_id).await;
                    let observation = self.backend_request_observation(
                        &context,
                        "backend_request_slow",
                        None,
                        wait_ms,
                        backend_process_id,
                        format!(
                            "Brokered Xcode MCP method '{}' is still pending after {} ms on lease '{}'",
                            method, wait_ms, context.lease_id
                        ),
                    );
                    self.record_observation(context.agent_execution_id, observation)
                        .await;
                    response_fut.await
                }
            }
        } else if self.config.spawn_init_timeout <= XCODE_MCP_SLOW_REQUEST_AFTER {
            match tokio::time::timeout(self.config.spawn_init_timeout, &mut response_fut).await {
                Ok(response) => response,
                Err(_) => Err(anyhow::anyhow!(
                    "xcode_mcp_initialize_timeout: timed out after {:?} waiting for brokered Xcode MCP method '{}' on lease '{}'",
                    self.config.spawn_init_timeout,
                    method,
                    context.lease_id
                )),
            }
        } else {
            tokio::select! {
                response = &mut response_fut => response,
                _ = tokio::time::sleep(XCODE_MCP_SLOW_REQUEST_AFTER) => {
                    let wait_ms = started.elapsed().as_millis() as i64;
                    let backend_process_id = backend.backend_process_id(&context.lease_id).await;
                    let observation = self.backend_request_observation(
                        &context,
                        "backend_request_slow",
                        None,
                        wait_ms,
                        backend_process_id,
                        format!(
                            "Brokered Xcode MCP method '{}' is still pending after {} ms on lease '{}'",
                            method, wait_ms, context.lease_id
                        ),
                    );
                    self.record_observation(context.agent_execution_id, observation)
                        .await;
                    let remaining = self
                        .config
                        .spawn_init_timeout
                        .saturating_sub(started.elapsed());
                    match tokio::time::timeout(remaining, &mut response_fut).await {
                        Ok(response) => response,
                        Err(_) => Err(anyhow::anyhow!(
                            "xcode_mcp_initialize_timeout: timed out after {:?} waiting for brokered Xcode MCP method '{}' on lease '{}'",
                            self.config.spawn_init_timeout,
                            method,
                            context.lease_id
                        )),
                    }
                }
            }
        };
        let latency_ms = started.elapsed().as_millis() as i64;
        let backend_process_id = backend.backend_process_id(&context.lease_id).await;
        let observation = match &response {
            Err(error) if error.to_string().contains("xcode_mcp_initialize_timeout") => self
                .backend_request_observation(
                    &context,
                    "backend_request_timeout",
                    Some(XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout),
                    latency_ms,
                    backend_process_id,
                    format!(
                        "Brokered Xcode MCP backend timed out method '{}' for lease '{}' after {} ms: {}",
                        method, context.lease_id, latency_ms, error
                    ),
                ),
            Ok(_) => self.backend_request_observation(
                &context,
                "backend_request_completed",
                None,
                latency_ms,
                backend_process_id,
                format!(
                    "Brokered Xcode MCP backend completed method '{}' for lease '{}' in {} ms",
                    method, context.lease_id, latency_ms
                ),
            ),
            Err(error) => self.backend_request_observation(
                &context,
                "backend_request_failed",
                Some(xcode_failure_class_from_backend_error(error)),
                latency_ms,
                backend_process_id,
                format!(
                    "Brokered Xcode MCP backend failed method '{}' for lease '{}' after {} ms: {}",
                    method, context.lease_id, latency_ms, error
                ),
            ),
        };
        self.record_observation(context.agent_execution_id, observation)
            .await;
        response
    }

    pub async fn warm_up_brokered_xcode_leases(&self, lease_ids: &[String]) -> Result<()> {
        if let Some(runtime) = &self.headless_runtime {
            for lease_id in lease_ids {
                let (invocation, digest) = {
                    let state = self.state.lock().await;
                    let lease = state
                        .leases
                        .get(lease_id)
                        .ok_or_else(|| anyhow::anyhow!("headless_lease_unavailable"))?;
                    let binding = lease
                        .headless_binding
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("headless_binding_required"))?;
                    (
                        lease
                            .agent_execution_id
                            .ok_or_else(|| anyhow::anyhow!("headless_invocation_required"))?,
                        binding.digest.clone(),
                    )
                };
                anyhow::ensure!(
                    runtime.binding_digest_for(invocation)? == digest,
                    "headless_binding_mismatch"
                );
                runtime.revalidate(invocation).await?;
                self.refresh_reserved_first_connect_deadline(lease_id)
                    .await?;
            }
            return Ok(());
        }
        Ok(())
    }

    async fn refresh_reserved_first_connect_deadline(&self, lease_id: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        let Some(lease) = state.leases.get_mut(lease_id) else {
            bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is not available");
        };
        if lease.state == XcodeMcpLeaseState::Reserved {
            lease.first_connect_deadline = Instant::now() + self.config.first_connect_timeout;
            lease.last_activity_at = Instant::now();
        }
        Ok(())
    }

    async fn filter_tools_list_response(
        &self,
        lease_id: &str,
        mut response: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if let Some(result) = response.get_mut("result") {
            let filtered = self
                .filter_tools_list_result(lease_id, std::mem::take(result))
                .await?;
            *result = filtered;
            return Ok(response);
        }
        self.filter_tools_list_result(lease_id, response).await
    }

    pub async fn mark_lease_active(&self, lease_id: &str) -> Result<()> {
        let (agent_execution_id, observation) = {
            let mut state = self.state.lock().await;
            let sibling_leases = state.leases.len().saturating_sub(1) as i64;
            let Some(lease) = state.leases.get_mut(lease_id) else {
                bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is not available");
            };
            if lease.state == XcodeMcpLeaseState::Active {
                lease.last_activity_at = Instant::now();
                return Ok(());
            }
            if lease.state == XcodeMcpLeaseState::Closing {
                bail!("xcode_mcp_first_connect_timeout: lease '{lease_id}' is closing");
            }
            lease.state = XcodeMcpLeaseState::Active;
            lease.last_activity_at = Instant::now();
            (
                lease.agent_execution_id,
                self.lease_observation(
                    lease_id.to_string(),
                    lease.endpoint.clone(),
                    lease.agent_execution_id,
                    "lease_active",
                    None,
                    format!(
                        "Activated brokered Xcode MCP lease '{lease_id}' after first HTTP connect"
                    ),
                    Some(sibling_leases),
                ),
            )
        };
        self.record_observation(agent_execution_id, observation)
            .await;
        Ok(())
    }

    pub async fn cleanup_first_connect_timeouts(&self) -> Result<Vec<String>> {
        let now = Instant::now();
        let mut observations = Vec::new();
        let mut expired_lease_ids = Vec::new();
        {
            let mut state = self.state.lock().await;
            let expired = state
                .leases
                .iter()
                .filter_map(|(lease_id, lease)| {
                    (lease.state == XcodeMcpLeaseState::Reserved
                        && lease.first_connect_deadline <= now)
                        .then(|| lease_id.clone())
                })
                .collect::<Vec<_>>();

            for lease_id in expired {
                let Some(lease) = state.leases.remove(&lease_id) else {
                    continue;
                };
                observations.push((
                    lease.agent_execution_id,
                    self.lease_observation(
                        lease_id.clone(),
                        lease.endpoint,
                        lease.agent_execution_id,
                        "first_connect_timeout",
                        Some(XcodeRuntimeFailureClass::XcodeMcpFirstConnectTimeout),
                        format!(
                            "Released brokered Xcode MCP lease '{lease_id}' after first-connect timeout"
                        ),
                        Some(state.leases.len() as i64),
                    ),
                ));
                expired_lease_ids.push(lease_id);
            }
        }

        for (agent_execution_id, observation) in observations {
            self.record_observation(agent_execution_id, observation)
                .await;
        }

        if !expired_lease_ids.is_empty() {
            self.queue_notify.notify_waiters();
        }

        Ok(expired_lease_ids)
    }

    pub async fn cleanup_idle_active_leases(&self) -> Result<Vec<String>> {
        self.cleanup_idle_active_leases_older_than(XCODE_MCP_ACTIVE_LEASE_IDLE_TIMEOUT)
            .await
    }

    pub async fn cleanup_idle_active_leases_older_than(
        &self,
        idle_timeout: Duration,
    ) -> Result<Vec<String>> {
        let now = Instant::now();
        let mut observations = Vec::new();
        let mut stale_lease_ids = Vec::new();
        {
            let mut state = self.state.lock().await;
            let stale = state
                .leases
                .iter()
                .filter_map(|(lease_id, lease)| {
                    (lease.state == XcodeMcpLeaseState::Active
                        && now.duration_since(lease.last_activity_at) >= idle_timeout)
                        .then(|| lease_id.clone())
                })
                .collect::<Vec<_>>();

            for lease_id in stale {
                let Some(lease) = state.leases.remove(&lease_id) else {
                    continue;
                };
                let idle_ms = now.duration_since(lease.last_activity_at).as_millis() as i64;
                observations.push((
                    lease.agent_execution_id,
                    self.lease_observation(
                        lease_id.clone(),
                        lease.endpoint,
                        lease.agent_execution_id,
                        "lease_idle_timeout",
                        Some(XcodeRuntimeFailureClass::BrokerInfrastructure),
                        format!(
                            "Released brokered Xcode MCP lease '{lease_id}' after {idle_ms} ms without provider activity"
                        ),
                        Some(state.leases.len() as i64),
                    ),
                ));
                stale_lease_ids.push(lease_id);
            }
            state.helper_cleanup_reaped_leases_total += stale_lease_ids.len() as u64;
        }

        for (agent_execution_id, observation) in observations {
            self.record_observation(agent_execution_id, observation)
                .await;
        }

        if !stale_lease_ids.is_empty() {
            self.release_backend_leases(&stale_lease_ids).await;
            self.queue_notify.notify_waiters();
        }

        Ok(stale_lease_ids)
    }

    fn broker_disabled(&self) -> bool {
        self.journal_authority_failure.is_some()
            || self.config.broker_disabled
            || env_flag_enabled("CHAINWORKS_XCODE_BROKER_DISABLED")
    }

    fn disabled_reason(&self) -> (&'static str, String) {
        if let Some(reason) = &self.journal_authority_failure {
            return (
                "xcode_journal_authority_unavailable",
                format!(
                    "Xcode journal authority unavailable: {reason}; operator recovery required"
                ),
            );
        }
        if self.config.broker_disabled {
            return (
                "xcode_mcp_broker_disabled",
                "Xcode broker disabled by configuration".into(),
            );
        }
        if env_flag_enabled("CHAINWORKS_XCODE_BROKER_DISABLED") {
            return (
                "xcode_mcp_broker_disabled",
                "Xcode broker disabled by CHAINWORKS_XCODE_BROKER_DISABLED".into(),
            );
        }
        ("xcode_mcp_broker_disabled", "Xcode broker disabled".into())
    }

    fn try_acquire_queue_permit(&self, lease_count: usize) -> Option<QueueLeasePermit<'_>> {
        loop {
            let current = self.queued_leases.load(Ordering::Acquire);
            let next = current.checked_add(lease_count)?;
            if next > self.config.max_queued_leases {
                return None;
            }
            if self
                .queued_leases
                .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(QueueLeasePermit {
                    queued_leases: &self.queued_leases,
                    lease_count,
                });
            }
        }
    }

    fn endpoint_for(&self, lease_id: &str) -> String {
        format!(
            "{}/{}",
            self.config.base_url.trim_end_matches('/'),
            lease_id
        )
    }

    async fn record_observation(
        &self,
        agent_execution_id: Option<AgentExecutionId>,
        observation: McpBrokerObservation,
    ) {
        let Some(agent_execution_id) = agent_execution_id else {
            return;
        };
        if let Err(err) = self
            .observation_sink
            .append_xcode_runtime_observation(
                agent_execution_id,
                XcodeRuntimeObservationUpdate::McpBrokerObservation(observation),
            )
            .await
        {
            self.observation_persistence_failures
                .fetch_add(1, Ordering::AcqRel);
            error!(
                agent_execution_id = %agent_execution_id,
                error = %err,
                metric = "xcode_observation_persist_failed_total",
                warning = "observation_persistence_degraded",
                "Failed to persist Xcode broker pool observation"
            );
        }
    }

    async fn release_backend_leases(&self, lease_ids: &[String]) {
        let Some(backend) = self.backend.as_ref() else {
            return;
        };
        for lease_id in lease_ids {
            if let Err(err) = backend.release_lease(lease_id).await {
                warn!(
                    lease_id = %lease_id,
                    error = %err,
                    "Failed to release Xcode MCP backend lease"
                );
            }
        }
    }

    fn lease_observation(
        &self,
        lease_id: String,
        endpoint: String,
        agent_execution_id: Option<AgentExecutionId>,
        disposition: impl Into<String>,
        failure_class: Option<XcodeRuntimeFailureClass>,
        status_update: impl Into<String>,
        sibling_leases_at_spawn: Option<i64>,
    ) -> McpBrokerObservation {
        McpBrokerObservation {
            source: "xcode_mcp_broker".to_string(),
            backend_start_disposition: disposition.into(),
            pool_id: Some(self.config.pool_id.clone()),
            lease_id: Some(lease_id),
            xcode_pid: None,
            backend_process_id: None,
            http_endpoint: Some(endpoint),
            xcode_home_disposition: None,
            xcode_tmpdir_disposition: None,
            simulator_selection: None,
            sibling_leases_at_spawn,
            backend_initialize_wait_ms: None,
            backend_startup_latency_ms: None,
            http_session_startup_latency_ms: None,
            backend_failure_class: failure_class,
            originating_execution_id: agent_execution_id.map(|id| id.to_string()),
            prompt_cycle_index: None,
            status_update: Some(status_update.into()),
        }
    }

    fn capacity_observation(
        &self,
        agent_execution_id: Option<AgentExecutionId>,
        requested: usize,
        active: usize,
    ) -> McpBrokerObservation {
        McpBrokerObservation {
            source: "xcode_mcp_broker".to_string(),
            backend_start_disposition: "capacity_rejected".to_string(),
            pool_id: Some(self.config.pool_id.clone()),
            lease_id: None,
            xcode_pid: None,
            backend_process_id: None,
            http_endpoint: None,
            xcode_home_disposition: None,
            xcode_tmpdir_disposition: None,
            simulator_selection: None,
            sibling_leases_at_spawn: Some(active as i64),
            backend_initialize_wait_ms: None,
            backend_startup_latency_ms: None,
            http_session_startup_latency_ms: None,
            backend_failure_class: Some(XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted),
            originating_execution_id: agent_execution_id.map(|id| id.to_string()),
            prompt_cycle_index: None,
            status_update: Some(format!(
                "Rejected {requested} Xcode MCP lease request(s): active lease capacity {} exhausted",
                self.config.max_active_leases
            )),
        }
    }

    fn disabled_observation(
        &self,
        agent_execution_id: Option<AgentExecutionId>,
        requested: usize,
        active: usize,
    ) -> McpBrokerObservation {
        McpBrokerObservation {
            source: "xcode_mcp_broker".to_string(),
            backend_start_disposition: if self.journal_authority_failure.is_some() {
                "journal_authority_unavailable"
            } else {
                "broker_disabled"
            }
            .to_owned(),
            pool_id: Some(self.config.pool_id.clone()),
            lease_id: None,
            xcode_pid: None,
            backend_process_id: None,
            http_endpoint: None,
            xcode_home_disposition: None,
            xcode_tmpdir_disposition: None,
            simulator_selection: None,
            sibling_leases_at_spawn: Some(active as i64),
            backend_initialize_wait_ms: None,
            backend_startup_latency_ms: None,
            http_session_startup_latency_ms: None,
            backend_failure_class: Some(XcodeRuntimeFailureClass::BrokerInfrastructure),
            originating_execution_id: agent_execution_id.map(|id| id.to_string()),
            prompt_cycle_index: None,
            status_update: Some(format!(
                "Rejected {requested} brokered Xcode MCP lease request(s): {}",
                self.disabled_reason().1
            )),
        }
    }

    fn queue_observation(
        &self,
        agent_execution_id: Option<AgentExecutionId>,
        requested: usize,
        active: usize,
        disposition: impl Into<String>,
        failure_class: Option<XcodeRuntimeFailureClass>,
        status_update: impl Into<String>,
    ) -> McpBrokerObservation {
        McpBrokerObservation {
            source: "xcode_mcp_broker".to_string(),
            backend_start_disposition: disposition.into(),
            pool_id: Some(self.config.pool_id.clone()),
            lease_id: None,
            xcode_pid: None,
            backend_process_id: None,
            http_endpoint: None,
            xcode_home_disposition: None,
            xcode_tmpdir_disposition: None,
            simulator_selection: None,
            sibling_leases_at_spawn: Some(active as i64),
            backend_initialize_wait_ms: Some(self.config.spawn_init_timeout.as_millis() as i64),
            backend_startup_latency_ms: None,
            http_session_startup_latency_ms: None,
            backend_failure_class: failure_class,
            originating_execution_id: agent_execution_id.map(|id| id.to_string()),
            prompt_cycle_index: None,
            status_update: Some(format!(
                "{} (requested {} lease(s), max queued {})",
                status_update.into(),
                requested,
                self.config.max_queued_leases
            )),
        }
    }

    fn backend_request_observation(
        &self,
        context: &XcodeMcpBackendRequestContext,
        disposition: impl Into<String>,
        failure_class: Option<XcodeRuntimeFailureClass>,
        latency_ms: i64,
        backend_process_id: Option<i64>,
        status_update: impl Into<String>,
    ) -> McpBrokerObservation {
        let mut observation = self.lease_observation(
            context.lease_id.clone(),
            context.endpoint.clone(),
            context.agent_execution_id,
            disposition,
            failure_class,
            status_update,
            None,
        );
        observation.backend_startup_latency_ms = Some(latency_ms);
        observation.backend_process_id = backend_process_id;
        observation
    }
}

#[async_trait]
impl XcodeBrokerLeaseAttacher for XcodeMcpBridgePool {
    async fn attach_brokered_xcode_leases(
        &self,
        req: &ExecutionRequest,
    ) -> Result<BrokeredXcodeLeaseAttachment> {
        let requested = req.brokered_xcode_intents();
        if requested.is_empty() {
            return Ok(BrokeredXcodeLeaseAttachment::new(req.clone()));
        }
        let requested_count = requested.len();
        if self.broker_disabled() {
            let active = self.active_lease_count().await;
            let observation =
                self.disabled_observation(req.agent_execution_id, requested_count, active);
            self.record_observation(req.agent_execution_id, observation)
                .await;
            // Keep the established pre-provider failure code while preserving
            // the actual startup cause in its bounded diagnostic and receipt.
            bail!("xcode_mcp_broker_disabled: {}", self.disabled_reason().1);
        }

        let binding_digest = match &self.headless_runtime {
            Some(runtime) => {
                runtime.validate_committed(req)?;
                Some(
                    runtime.binding_digest_for(
                        req.agent_execution_id
                            .ok_or_else(|| anyhow::anyhow!("headless_invocation_required"))?,
                    )?,
                )
            }
            None => None,
        };
        let mut replacements: HashMap<usize, AcpMcpServerPayload> = HashMap::new();
        let mut observations = Vec::new();
        let mut lease_ids = Vec::new();
        let mut queue_permit = None;
        let queue_deadline = tokio::time::Instant::now() + self.config.queue_timeout;

        loop {
            let capacity_available = self.queue_notify.notified();
            let mut state = self.state.lock().await;
            // A queue wait must not turn an expired or dropped ticket into a lease.
            if let Some(runtime) = &self.headless_runtime {
                runtime.validate_committed(req)?;
            }
            let active = state.leases.len();
            if active + requested_count > self.config.max_active_leases {
                drop(state);

                if requested_count > self.config.max_active_leases {
                    let observation =
                        self.capacity_observation(req.agent_execution_id, requested_count, active);
                    self.record_observation(req.agent_execution_id, observation)
                        .await;
                    bail!(
                        "xcode_mcp_capacity_exhausted: requested {} brokered Xcode MCP lease(s) exceeds capacity {}",
                        requested_count,
                        self.config.max_active_leases
                    );
                }

                if queue_permit.is_none() {
                    let Some(permit) = self.try_acquire_queue_permit(requested_count) else {
                        let observation = self.capacity_observation(
                            req.agent_execution_id,
                            requested_count,
                            active,
                        );
                        self.record_observation(req.agent_execution_id, observation)
                            .await;
                        bail!(
                            "xcode_mcp_capacity_exhausted: requested {} brokered Xcode MCP lease(s) with {} active, {} queued, capacity {}, and queue capacity {}",
                            requested_count,
                            active,
                            self.queued_lease_count(),
                            self.config.max_active_leases,
                            self.config.max_queued_leases
                        );
                    };
                    queue_permit = Some(permit);
                    let observation = self.queue_observation(
                        req.agent_execution_id,
                        requested_count,
                        active,
                        "queue_waiting",
                        None,
                        "Waiting for Xcode MCP bridge lease capacity",
                    );
                    self.record_observation(req.agent_execution_id, observation)
                        .await;
                    continue;
                }

                if tokio::time::timeout_at(queue_deadline, capacity_available)
                    .await
                    .is_err()
                {
                    let observation = self.queue_observation(
                        req.agent_execution_id,
                        requested_count,
                        active,
                        "queue_timeout",
                        Some(XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted),
                        "Timed out waiting for Xcode MCP bridge lease capacity",
                    );
                    self.record_observation(req.agent_execution_id, observation)
                        .await;
                    bail!(
                        "xcode_mcp_capacity_exhausted: timed out after {:?} waiting for {} brokered Xcode MCP lease(s)",
                        self.config.queue_timeout,
                        requested_count
                    );
                }

                continue;
            }

            for (index, server) in req.mcp_servers.iter().enumerate() {
                let ResolvedMcpServerTransport::XcodeBrokerIntent { intent } = &server.transport
                else {
                    continue;
                };
                let lease_id = format!("lease-{}", Uuid::new_v4());
                let endpoint = self.endpoint_for(&lease_id);
                let bearer_token = format!("xcode-lease-{}", Uuid::new_v4());
                let mut headers = BTreeMap::new();
                headers.insert(
                    "Authorization".to_string(),
                    format!("Bearer {bearer_token}"),
                );

                state.leases.insert(
                    lease_id.clone(),
                    LeaseRecord {
                        run_id: req.run_id,
                        agent_execution_id: req.agent_execution_id,
                        endpoint: endpoint.clone(),
                        authorization_hash: hash_secret(&bearer_token),
                        state: XcodeMcpLeaseState::Reserved,
                        last_activity_at: Instant::now(),
                        first_connect_deadline: Instant::now() + self.config.first_connect_timeout,
                        mcp_policy: BrokerMcpPolicy::from_intent(
                            intent,
                            &self.config.tool_allowlists_by_hash,
                        ),
                        headless_binding: binding_digest.as_ref().map(|digest| {
                            HeadlessLeaseBinding {
                                digest: digest.clone(),
                                session_generation_id: req.session_generation_id.clone(),
                                runtime_id: intent.runtime_id.clone(),
                            }
                        }),
                    },
                );
                let sibling_leases = state.leases.len().saturating_sub(1) as i64;
                observations.push(self.lease_observation(
                    lease_id.clone(),
                    endpoint.clone(),
                    req.agent_execution_id,
                    "lease_reserved",
                    None,
                    lease_reserved_status(&lease_id, &intent.runtime_id),
                    Some(sibling_leases),
                ));
                lease_ids.push(lease_id);
                replacements.insert(
                    index,
                    AcpMcpServerPayload {
                        id: intent.runtime_id.clone(),
                        extension_id: intent.extension_id.clone(),
                        transport: ResolvedMcpServerTransport::Http {
                            url: endpoint,
                            headers,
                        },
                    },
                );
            }
            break;
        }
        drop(queue_permit.take());

        for observation in observations {
            self.record_observation(req.agent_execution_id, observation)
                .await;
        }

        let mut attached = req.clone();
        for (index, replacement) in replacements {
            attached.mcp_servers[index] = replacement;
        }

        Ok(BrokeredXcodeLeaseAttachment {
            request: attached,
            lease_ids,
        })
    }

    async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> Result<()> {
        let mut observations = Vec::new();
        let mut released_any = false;
        {
            let mut state = self.state.lock().await;
            for lease_id in lease_ids {
                let sibling_leases = state.leases.len().saturating_sub(1) as i64;
                let Some(lease) = state.leases.get_mut(lease_id) else {
                    continue;
                };
                lease.state = XcodeMcpLeaseState::Closing;
                observations.push((
                    lease.agent_execution_id,
                    self.lease_observation(
                        lease_id.clone(),
                        lease.endpoint.clone(),
                        lease.agent_execution_id,
                        "lease_closing",
                        None,
                        format!("Closing brokered Xcode MCP lease '{lease_id}'"),
                        Some(sibling_leases),
                    ),
                ));
                let Some(lease) = state.leases.remove(lease_id) else {
                    continue;
                };
                released_any = true;
                observations.push((
                    lease.agent_execution_id,
                    self.lease_observation(
                        lease_id.clone(),
                        lease.endpoint,
                        lease.agent_execution_id,
                        "lease_released",
                        None,
                        format!("Released brokered Xcode MCP lease '{lease_id}'"),
                        Some(state.leases.len() as i64),
                    ),
                ));
            }
        }

        for (agent_execution_id, observation) in observations {
            self.record_observation(agent_execution_id, observation)
                .await;
        }
        if released_any {
            self.release_backend_leases(lease_ids).await;
            self.queue_notify.notify_waiters();
        }

        Ok(())
    }

    async fn warm_up_brokered_xcode_leases(&self, lease_ids: &[String]) -> Result<()> {
        XcodeMcpBridgePool::warm_up_brokered_xcode_leases(self, lease_ids).await
    }

    async fn rebind_brokered_xcode_leases(
        &self,
        lease_ids: &[String],
        req: &ExecutionRequest,
    ) -> Result<()> {
        if lease_ids.is_empty() {
            return Ok(());
        }
        // Legacy constructors are retained for fixtures; only the native runtime
        // constructor admits production headless leases.
        let Some(runtime) = &self.headless_runtime else {
            return Ok(());
        };
        anyhow::ensure!(
            !self.broker_disabled(),
            "xcode_mcp_broker_disabled: broker is disabled"
        );
        runtime.validate_committed(req)?;
        let invocation = req
            .agent_execution_id
            .ok_or_else(|| anyhow::anyhow!("headless_invocation_required"))?;
        runtime.revalidate(invocation).await?;
        let digest = runtime.binding_digest_for(invocation)?;
        let generation = req
            .session_generation_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("headless_generation_required"))?;
        let requested = req.brokered_xcode_intents();
        let mut policies: HashMap<_, _> = requested
            .iter()
            .map(|intent| {
                (
                    intent.runtime_id.as_str(),
                    BrokerMcpPolicy::from_intent(intent, &self.config.tool_allowlists_by_hash),
                )
            })
            .collect();
        anyhow::ensure!(
            policies.len() == requested.len()
                && policies.len() == lease_ids.len()
                && lease_ids.iter().collect::<BTreeSet<_>>().len() == lease_ids.len(),
            "headless_lease_scope_mismatch"
        );
        let mut state = self.state.lock().await;
        runtime.validate_committed(req)?;
        // Consume each runtime scope once and validate the entire set before
        // changing any owner. The existing endpoint and bearer hash stay intact.
        for lease_id in lease_ids {
            let lease = state
                .leases
                .get(lease_id)
                .ok_or_else(|| anyhow::anyhow!("headless_lease_unavailable"))?;
            let binding = lease
                .headless_binding
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("headless_binding_required"))?;
            anyhow::ensure!(
                lease.state != XcodeMcpLeaseState::Closing
                    && lease.run_id == req.run_id
                    && binding.digest == digest
                    && binding.session_generation_id.as_deref() == Some(generation)
                    && policies.remove(binding.runtime_id.as_str()).as_ref()
                        == Some(&lease.mcp_policy),
                "headless_lease_binding_mismatch"
            );
        }
        for lease_id in lease_ids {
            let lease = state
                .leases
                .get_mut(lease_id)
                .expect("validated lease under the same lock");
            lease.agent_execution_id = Some(invocation);
            lease.last_activity_at = Instant::now();
        }
        Ok(())
    }
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn authorization_hash_from_header(header: Option<&str>) -> Option<String> {
    let value = header?.trim();
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))?
        .trim();
    (!token.is_empty()).then(|| hash_secret(token))
}

fn lease_reserved_status(lease_id: &str, runtime_id: &str) -> String {
    format!("Reserved brokered Xcode MCP lease '{lease_id}' for runtime '{runtime_id}'")
}

fn xcode_failure_class_from_backend_error(error: &anyhow::Error) -> XcodeRuntimeFailureClass {
    let message = error.to_string();
    if message.contains("xcode_mcp_initialize_timeout") {
        XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout
    } else if message.contains("xcode_mcp_action_required") {
        XcodeRuntimeFailureClass::XcodeMcpActionRequired
    } else if message.contains("xcode_mcp_first_connect_timeout") {
        XcodeRuntimeFailureClass::XcodeMcpFirstConnectTimeout
    } else if message.contains("pool_pid_drift") {
        XcodeRuntimeFailureClass::PoolPidDrift
    } else if message.contains("host_env_unavailable") {
        XcodeRuntimeFailureClass::HostEnvUnavailable
    } else if message.contains("xcode_mcp_backend")
        || message.contains("backend process")
        || message.contains("backend response")
    {
        XcodeRuntimeFailureClass::PerLeaseBackend
    } else {
        XcodeRuntimeFailureClass::BrokerInfrastructure
    }
}

fn xcode_broker_health_reason(
    state: XcodeBrokerHealthState,
    broker_disabled: bool,
    backend_available: bool,
    active_leases: usize,
    stale_lease_count: usize,
    queued_leases: usize,
    max_active_leases: usize,
    observation_persistence_failures: u64,
) -> (String, String) {
    if broker_disabled || state == XcodeBrokerHealthState::Disabled {
        return (
            "xcode_mcp_broker_disabled".to_string(),
            "Xcode broker disabled".to_string(),
        );
    }
    if !backend_available || state == XcodeBrokerHealthState::Failed {
        return (
            "xcode_mcp_backend_unavailable".to_string(),
            "Xcode broker failed: backend unavailable".to_string(),
        );
    }
    if stale_lease_count > 0 {
        return (
            "xcode_mcp_stale_leases".to_string(),
            format!(
                "Xcode broker degraded: {stale_lease_count} stale helper lease(s) need cleanup"
            ),
        );
    }
    if observation_persistence_failures > 0 {
        return (
            "xcode_observation_persist_failed".to_string(),
            "Xcode broker degraded: observation persistence failures".to_string(),
        );
    }
    if queued_leases > 0 || active_leases >= max_active_leases {
        return (
            "xcode_mcp_capacity_backpressure".to_string(),
            "Xcode broker degraded: capacity backpressure".to_string(),
        );
    }
    ("healthy".to_string(), "Xcode broker healthy".to_string())
}

fn hash_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    format!("{digest:x}")
}

#[cfg(test)]
pub(crate) mod headless_fixture {
    use super::*;
    use crate::{
        execution_root::resolve_execution_root,
        xcode_coordinator::{
            CoordinatorError, CoordinatorLimits, FixtureJournalAuthority, ProjectHoldCheck,
            WorkspaceAccessCoordinator,
        },
        xcode_headless::{HeadlessPeer, HeadlessPeerFactory, HeadlessWorkspaceController},
        xcode_headless_host::{
            HeadlessHostInspector, HostSnapshot, ServiceGeneration, TrustedProject,
        },
        xcode_headless_runtime::{
            HeadlessPreparationInput, HeadlessProjectTrust, HeadlessRuntime,
            PreparedXcodeInvocation,
        },
        XcodeDispatchDecision, XcodeEffectJournal, XcodeJournalError, XcodeJournalResult,
    };
    use domain::xcode_effect::{
        AttemptRevision, AttemptState, Completion, HistoricalResult, NormalizedIntent, ProjectKey,
        StoredAttempt,
    };
    use serde_json::{json, Value};

    #[derive(Default)]
    pub(crate) struct Journal(Mutex<HashMap<Uuid, StoredAttempt>>);

    #[async_trait]
    impl XcodeEffectJournal for Journal {
        async fn prepare(&self, intent: &NormalizedIntent) -> XcodeJournalResult<StoredAttempt> {
            intent.validate().map_err(XcodeJournalError::InvalidInput)?;
            let mut rows = self.0.lock().await;
            let row = StoredAttempt {
                sequence: rows.len() as i64 + 1,
                attempt_id: Uuid::new_v4(),
                nonce: Uuid::new_v4(),
                intent: intent.clone(),
                state: AttemptState::Prepared,
                revision: 1,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                dispatched_at: None,
                completed_at: None,
                outcome: None,
                result_digest: None,
                uncertainty_reason: None,
                settlement_proof: None,
                reconciliation: None,
                reconciliation_evidence_ref: None,
            };
            rows.insert(row.attempt_id, row.clone());
            Ok(row)
        }
        async fn dispatch(
            &self,
            nonce: Uuid,
            digest: &str,
            revision: i64,
        ) -> XcodeJournalResult<XcodeDispatchDecision> {
            let mut rows = self.0.lock().await;
            let row = rows
                .values_mut()
                .find(|row| row.nonce == nonce)
                .ok_or(XcodeJournalError::NotFound)?;
            if row.revision != revision
                || row.intent.request_digest != digest
                || row.state != AttemptState::Prepared
            {
                return Err(XcodeJournalError::RevisionConflict);
            }
            row.state = AttemptState::Dispatched;
            row.revision += 1;
            row.dispatched_at = Some(Utc::now());
            Ok(XcodeDispatchDecision::Dispatch(row.clone()))
        }
        async fn complete(
            &self,
            attempt: AttemptRevision,
            completion: &Completion,
        ) -> XcodeJournalResult<StoredAttempt> {
            let mut rows = self.0.lock().await;
            let row = rows
                .get_mut(&attempt.attempt_id)
                .ok_or(XcodeJournalError::NotFound)?;
            if row.revision != attempt.revision || row.state != AttemptState::Dispatched {
                return Err(XcodeJournalError::RevisionConflict);
            }
            match completion {
                Completion::Succeeded { outcome, proof }
                | Completion::Failed { outcome, proof } => {
                    row.state = if matches!(completion, Completion::Succeeded { .. }) {
                        AttemptState::Succeeded
                    } else {
                        AttemptState::Failed
                    };
                    row.outcome = Some(outcome.clone());
                    row.result_digest = Some(outcome.result_digest.clone());
                    row.settlement_proof = Some(proof.clone());
                }
                Completion::Unknown { reason } => {
                    row.state = AttemptState::Unknown;
                    row.uncertainty_reason = Some(*reason);
                }
            }
            row.revision += 1;
            row.completed_at = Some(Utc::now());
            Ok(row.clone())
        }
        async fn cancel(
            &self,
            _: AttemptRevision,
            _: &HistoricalResult,
        ) -> XcodeJournalResult<StoredAttempt> {
            Err(XcodeJournalError::InvalidTransition)
        }
        async fn get(&self, id: Uuid) -> XcodeJournalResult<Option<StoredAttempt>> {
            Ok(self.0.lock().await.get(&id).cloned())
        }
    }

    struct Holds;
    #[async_trait]
    impl ProjectHoldCheck for Holds {
        async fn is_held(&self, _: &ProjectKey) -> Result<bool, CoordinatorError> {
            Ok(false)
        }
    }
    struct Trust;
    #[async_trait]
    impl HeadlessProjectTrust for Trust {
        async fn check(&self, _: &TrustedProject) -> Result<String> {
            Ok("a".repeat(64))
        }
    }

    pub(crate) struct Host {
        pub(crate) snapshot: Mutex<HostSnapshot>,
        pub(crate) opens: AtomicUsize,
    }
    #[async_trait]
    impl HeadlessHostInspector for Host {
        async fn inspect(&self) -> Result<HostSnapshot> {
            Ok(self.snapshot.lock().await.clone())
        }
    }
    struct Peers(Arc<Host>);
    struct Peer(Arc<Host>);
    #[async_trait]
    impl HeadlessPeerFactory for Peers {
        async fn connect(
            &self,
            _: &HostSnapshot,
            _: tokio::time::Instant,
        ) -> Result<Box<dyn HeadlessPeer>> {
            Ok(Box::new(Peer(self.0.clone())))
        }
    }
    #[async_trait]
    impl HeadlessPeer for Peer {
        async fn initialize(&mut self) -> Result<()> {
            Ok(())
        }
        async fn open(&mut self, path: &str) -> Result<Value> {
            self.0.opens.fetch_add(1, Ordering::SeqCst);
            self.0.snapshot.lock().await.open_projects = vec![path.into()];
            Ok(
                json!({"isError":false,"structuredContent":{"workspaceIdentifier":"fixture-workspace","workspacePath":path}}),
            )
        }
        async fn read(&mut self, args: Value) -> Result<Value> {
            Ok(
                json!({"isError":false,"structuredContent":{"content":"1\tknown","filePath":args["filePath"],"fileSize":5,"totalLines":1,"linesRead":1,"startLine":1}}),
            )
        }
    }

    pub(crate) struct Fixture {
        pub(crate) runtime: Arc<HeadlessRuntime>,
        pub(crate) journal: Arc<Journal>,
        pub(crate) host: Arc<Host>,
        pub(crate) root: domain::execution_root::ResolvedExecutionRoot,
        _dir: tempfile::TempDir,
    }
    impl Fixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let package = base.join("repo/Fixture.xcodeproj");
            std::fs::create_dir_all(&package).unwrap();
            std::fs::write(package.join("project.pbxproj"), "// fixture").unwrap();
            let database = base.join("journal-identity");
            std::fs::write(&database, "disposable identity fixture, not a database").unwrap();
            let authority =
                FixtureJournalAuthority::open(&base.join("authority"), &database).unwrap();
            let coordinator = WorkspaceAccessCoordinator::new(
                CoordinatorLimits {
                    queue_capacity: 2,
                    queue_timeout: Duration::from_millis(100),
                },
                Arc::new(Holds),
            )
            .unwrap();
            let root =
                resolve_execution_root(base.join("repo").to_str().unwrap(), None, false, None)
                    .unwrap();
            let host = Arc::new(Host {
                snapshot: Mutex::new(HostSnapshot {
                    generation: ServiceGeneration {
                        uid: unsafe { libc::geteuid() },
                        pid: 42,
                        start_sec: 10,
                        start_usec: 1,
                        boot_id: "fixture-boot".into(),
                        developer_dir: "/fixture/Developer".into(),
                        executable: "/fixture/service".into(),
                        bundle_id: "com.apple.dt.mcp-server".into(),
                        build: "fixture".into(),
                        xcode_build: "27A266a".into(),
                    },
                    operator_home: "/fixture/home".into(),
                    account_name: "fixture".into(),
                    darwin_tmpdir: "/fixture/tmp".into(),
                    open_projects: vec![],
                }),
                opens: AtomicUsize::new(0),
            });
            let controller = Arc::new(HeadlessWorkspaceController::new(
                host.clone(),
                Arc::new(Peers(host.clone())),
            ));
            Self {
                runtime: HeadlessRuntime::new_fixture(
                    controller,
                    coordinator,
                    Arc::new(Trust),
                    authority,
                ),
                journal: Arc::new(Journal::default()),
                host,
                root,
                _dir: dir,
            }
        }
        pub(crate) fn input(&self, req: &ExecutionRequest) -> HeadlessPreparationInput {
            HeadlessPreparationInput {
                run_id: req.run_id,
                invocation_id: req.agent_execution_id.unwrap(),
                owner_lineage: req.owner_id.clone().unwrap(),
                root: self.root.clone(),
                project_selector: None,
                permission_policy: json!({"xcode_headless":{"read":true,"gates":[]}}),
                timeout: Duration::from_secs(10),
            }
        }
        pub(crate) async fn prepare(&self, req: &ExecutionRequest) -> PreparedXcodeInvocation {
            let prepared = self
                .runtime
                .prepare(self.input(req), self.journal.clone())
                .await
                .unwrap();
            self.runtime.commit(&prepared, req).unwrap();
            prepared
        }
        pub(crate) fn request(&self) -> ExecutionRequest {
            let mut req: ExecutionRequest = serde_json::from_value(json!({
                "run_id":RunId::new(), "stage_id":"fixture", "attempt_number":1, "agent_id":"fixture", "provider":"fixture",
                "workspace_root":self.root.effective, "prompt":"fixture", "owner_kind":"stage_execution", "owner_id":"fixture-owner"
            })).unwrap();
            req.agent_execution_id = Some(AgentExecutionId::new());
            req.session_generation_id = Some("fixture-generation".into());
            req.mcp_servers = vec![AcpMcpServerPayload {
                id: "fixture".into(),
                extension_id: "xcode".into(),
                transport: ResolvedMcpServerTransport::XcodeBrokerIntent {
                    intent: crate::BrokeredXcodeMcpIntent {
                        extension_id: "xcode".into(),
                        runtime_id: "fixture".into(),
                        server_id: "xcode".into(),
                        workspace_root: Some(req.workspace_root.clone()),
                        xcode_pid_selector: None,
                        runtime_profile_id: None,
                        permission_profile_id: None,
                        resolved_tool_allowlist_hash: None,
                        provider_http_required: true,
                    },
                },
            }];
            req
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth_fixture_lease() -> LeaseRecord {
        LeaseRecord {
            run_id: RunId::new(),
            agent_execution_id: Some(AgentExecutionId::new()),
            endpoint: "http://127.0.0.1:0/xcode-mcp/fixture".into(),
            authorization_hash: hash_secret("fixture-token"),
            state: XcodeMcpLeaseState::Reserved,
            last_activity_at: Instant::now(),
            first_connect_deadline: Instant::now() + Duration::from_secs(60),
            mcp_policy: BrokerMcpPolicy::allow_all(),
            headless_binding: None,
        }
    }

    #[tokio::test]
    async fn configuration_disable_does_not_claim_an_environment_kill_switch() {
        let pool = XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig {
            broker_disabled: true,
            ..Default::default()
        });
        let fixture = headless_fixture::Fixture::new();
        let error = pool
            .attach_brokered_xcode_leases(&fixture.request())
            .await
            .unwrap_err();
        assert!(error.to_string().starts_with("xcode_mcp_broker_disabled:"));
        assert!(
            !error
                .to_string()
                .contains("CHAINWORKS_XCODE_BROKER_DISABLED"),
            "{error}"
        );
        let observation = pool.disabled_observation(None, 1, 0);
        assert!(!observation
            .status_update
            .unwrap()
            .contains("CHAINWORKS_XCODE_BROKER_DISABLED"));
        assert_eq!(pool.active_lease_count().await, 0);
        assert_eq!(pool.queued_lease_count(), 0);
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn authority_failure_is_preserved_without_env_flag_and_never_admits_a_lease() {
        use crate::xcode_coordinator::CoordinatorError;
        let fixture = headless_fixture::Fixture::new();
        for reason in [
            CoordinatorError::AuthorityMismatch,
            CoordinatorError::AuthorityMissing,
            CoordinatorError::AuthorityBusy,
            CoordinatorError::AuthorityCorrupt,
        ] {
            let code = reason.to_string();
            let pool = XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig::default())
                .with_journal_authority_failure(reason);
            let health = pool.health_snapshot().await;
            assert_eq!(health.state, XcodeBrokerHealthState::Disabled);
            assert_eq!(health.reason_code, "xcode_journal_authority_unavailable");
            assert!(health.operator_message.contains(&code));
            assert!(!health
                .operator_message
                .contains("CHAINWORKS_XCODE_BROKER_DISABLED"));
            assert!(!health.can_acquire_new_xcode_leases);
            assert!(!health.backend_available);
            let error = pool
                .attach_brokered_xcode_leases(&fixture.request())
                .await
                .unwrap_err();
            assert!(error.to_string().starts_with("xcode_mcp_broker_disabled:"));
            assert!(error.to_string().contains(&code));
            assert!(!error
                .to_string()
                .contains("CHAINWORKS_XCODE_BROKER_DISABLED"));
            let observation = pool.disabled_observation(None, 1, 0);
            assert_eq!(
                observation.backend_start_disposition,
                "journal_authority_unavailable"
            );
            assert!(observation.status_update.unwrap().contains(&code));
            assert_eq!(pool.active_lease_count().await, 0);
            assert_eq!(pool.queued_lease_count(), 0);
        }
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn headless_auth_verifies_lease_before_disclosing_disabled_state() {
        let pool = XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig {
            broker_disabled: true,
            ..Default::default()
        });
        pool.state
            .lock()
            .await
            .leases
            .insert("fixture".into(), auth_fixture_lease());
        for (lease, bearer) in [
            ("fixture", None),
            ("fixture", Some("Bearer incorrect")),
            ("unowned", Some("Bearer fixture-token")),
        ] {
            let error = pool
                .authorize_and_mark_lease_active(lease, bearer)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "xcode_mcp_unauthorized: unauthorized");
        }
        let error = pool
            .authorize_and_mark_lease_active("fixture", Some("Bearer fixture-token"))
            .await
            .unwrap_err();
        assert!(error.to_string().starts_with("xcode_mcp_broker_disabled:"));
        assert_eq!(
            pool.lease_state("fixture").await,
            Some(XcodeMcpLeaseState::Reserved)
        );
    }

    #[tokio::test]
    async fn headless_auth_closing_and_unknown_leases_have_identical_denials() {
        let pool = XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig::default());
        let mut lease = auth_fixture_lease();
        lease.state = XcodeMcpLeaseState::Closing;
        pool.state
            .lock()
            .await
            .leases
            .insert("fixture".into(), lease);
        for lease in ["fixture", "unowned"] {
            let error = pool
                .authorize_and_mark_lease_active(lease, Some("Bearer fixture-token"))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "xcode_mcp_unauthorized: unauthorized");
        }
    }

    fn headless_pool(fixture: &headless_fixture::Fixture) -> XcodeMcpBridgePool {
        XcodeMcpBridgePool::new_with_headless_runtime(
            XcodeMcpBridgePoolConfig {
                ..Default::default()
            },
            Arc::new(NoopXcodeRuntimeObservationSink),
            fixture.runtime.clone(),
        )
    }

    #[tokio::test]
    async fn headless_pool_requires_committed_ticket_before_exposing_lease() {
        let fixture = headless_fixture::Fixture::new();
        let pool = headless_pool(&fixture);
        let req = fixture.request();
        assert!(pool.attach_brokered_xcode_leases(&req).await.is_err());
        assert_eq!(pool.active_lease_count().await, 0);
        let prepared = fixture
            .runtime
            .prepare(fixture.input(&req), fixture.journal.clone())
            .await
            .unwrap();
        assert!(pool.attach_brokered_xcode_leases(&req).await.is_err());
        assert_eq!(pool.active_lease_count().await, 0);
        fixture.runtime.commit(&prepared, &req).unwrap();
        let attachment = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        assert_eq!(attachment.lease_ids.len(), 1);
        assert!(pool.state.lock().await.leases[&attachment.lease_ids[0]]
            .headless_binding
            .is_some());
    }

    #[tokio::test]
    async fn headless_pool_warmup_only_revalidates_committed_binding() {
        let fixture = headless_fixture::Fixture::new();
        let req = fixture.request();
        let prepared = fixture.prepare(&req).await;
        let pool = headless_pool(&fixture);
        let attached = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        pool.warm_up_brokered_xcode_leases(&attached.lease_ids)
            .await
            .unwrap();
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 1);
        assert!(pool
            .forward_json_rpc_request(
                &attached.lease_ids[0],
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"ping"})
            )
            .await
            .is_err());
        fixture.host.snapshot.lock().await.generation.start_usec += 1;
        assert!(pool
            .warm_up_brokered_xcode_leases(&attached.lease_ids)
            .await
            .is_err());
        drop(prepared);
    }

    #[tokio::test]
    async fn headless_warmup_refreshes_expired_first_connect_deadline() {
        let fixture = headless_fixture::Fixture::new();
        let req = fixture.request();
        let _prepared = fixture.prepare(&req).await;
        let pool = XcodeMcpBridgePool::new_with_headless_runtime(
            XcodeMcpBridgePoolConfig {
                first_connect_timeout: Duration::from_millis(200),
                ..Default::default()
            },
            Arc::new(NoopXcodeRuntimeObservationSink),
            fixture.runtime.clone(),
        );
        let attached = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        tokio::time::sleep(Duration::from_millis(210)).await;
        assert!(
            pool.state.lock().await.leases[&attached.lease_ids[0]].first_connect_deadline
                <= Instant::now()
        );
        pool.warm_up_brokered_xcode_leases(&attached.lease_ids)
            .await
            .unwrap();
        assert!(pool
            .cleanup_first_connect_timeouts()
            .await
            .unwrap()
            .is_empty());
        assert_eq!(pool.active_lease_count().await, 1);
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(210)).await;
        assert_eq!(
            pool.cleanup_first_connect_timeouts().await.unwrap(),
            attached.lease_ids
        );
        assert_eq!(pool.active_lease_count().await, 0);
    }

    #[tokio::test]
    async fn headless_pool_rebind_preserves_endpoint_and_token_for_exact_generation() {
        let fixture = headless_fixture::Fixture::new();
        let mut req = fixture.request();
        let prepared = fixture.prepare(&req).await;
        let digest = prepared.binding_digest().to_owned();
        let pool = headless_pool(&fixture);
        let active = fixture.runtime.begin_prompt(&req).unwrap();
        let attachment = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        let lease_id = &attachment.lease_ids[0];
        let original = pool.state.lock().await.leases[lease_id].clone();
        let ping = serde_json::json!({"jsonrpc":"2.0","id":"kept","method":"ping"});
        assert_eq!(
            pool.forward_json_rpc_request(lease_id, ping.clone())
                .await
                .unwrap()["id"],
            "kept"
        );
        drop(active);
        drop(prepared);
        req.agent_execution_id = Some(AgentExecutionId::new());
        req.reuse_existing_session = true;
        let prepared = fixture.prepare(&req).await;
        assert_eq!(prepared.binding_digest(), digest);
        let active = fixture.runtime.begin_prompt(&req).unwrap();
        pool.rebind_brokered_xcode_leases(&attachment.lease_ids, &req)
            .await
            .unwrap();
        let rebound = pool.state.lock().await.leases[lease_id].clone();
        assert_eq!(rebound.agent_execution_id, req.agent_execution_id);
        assert_eq!(rebound.endpoint, original.endpoint);
        assert_eq!(rebound.authorization_hash, original.authorization_hash);
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 1);
        assert_eq!(
            pool.forward_json_rpc_request(lease_id, ping.clone())
                .await
                .unwrap()["id"],
            "kept"
        );
        drop(active);
        assert!(pool.forward_json_rpc_request(lease_id, ping).await.is_err());
        drop(prepared);
    }

    #[tokio::test]
    async fn headless_pool_rebind_rejects_changed_binding_or_generation_without_mutation() {
        for change_policy in [false, true] {
            let fixture = headless_fixture::Fixture::new();
            let mut req = fixture.request();
            let prepared = fixture.prepare(&req).await;
            let pool = headless_pool(&fixture);
            let attached = pool.attach_brokered_xcode_leases(&req).await.unwrap();
            let before = pool.state.lock().await.leases[&attached.lease_ids[0]].clone();
            drop(prepared);
            req.agent_execution_id = Some(AgentExecutionId::new());
            req.reuse_existing_session = true;
            let mut input = fixture.input(&req);
            if change_policy {
                input.permission_policy =
                    serde_json::json!({"xcode_headless":{"read":true,"gates":["build"]}});
            } else {
                req.session_generation_id = Some("foreign-generation".into());
            }
            let prepared = fixture
                .runtime
                .prepare(input, fixture.journal.clone())
                .await
                .unwrap();
            fixture.runtime.commit(&prepared, &req).unwrap();
            assert!(pool
                .rebind_brokered_xcode_leases(&attached.lease_ids, &req)
                .await
                .is_err());
            let after = pool.state.lock().await.leases[&attached.lease_ids[0]].clone();
            assert_eq!(after.agent_execution_id, before.agent_execution_id);
            assert_eq!(after.authorization_hash, before.authorization_hash);
        }
    }

    #[tokio::test]
    async fn headless_pool_rebind_requires_one_to_one_runtime_scope() {
        let fixture = headless_fixture::Fixture::new();
        let mut req = fixture.request();
        req.mcp_servers.push(req.mcp_servers[0].clone());
        let prepared = fixture.prepare(&req).await;
        let pool = headless_pool(&fixture);
        let attached = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        let old_invocation = req.agent_execution_id;
        drop(prepared);
        req.agent_execution_id = Some(AgentExecutionId::new());
        req.reuse_existing_session = true;
        let ResolvedMcpServerTransport::XcodeBrokerIntent { intent } =
            &mut req.mcp_servers[1].transport
        else {
            panic!("fixture broker intent expected");
        };
        intent.runtime_id = "second-runtime".into();
        let _prepared = fixture.prepare(&req).await;
        assert!(pool
            .rebind_brokered_xcode_leases(&attached.lease_ids, &req)
            .await
            .is_err());
        let state = pool.state.lock().await;
        for lease_id in &attached.lease_ids {
            assert_eq!(state.leases[lease_id].agent_execution_id, old_invocation);
        }
    }

    struct FailingObservationSink;

    #[async_trait]
    impl XcodeRuntimeObservationSink for FailingObservationSink {
        async fn append_xcode_runtime_observation(
            &self,
            _agent_execution_id: AgentExecutionId,
            _update: XcodeRuntimeObservationUpdate,
        ) -> Result<()> {
            bail!("fixture persistence failure")
        }
    }

    struct NoopBackend;

    #[async_trait]
    impl XcodeMcpBackend for NoopBackend {
        async fn forward_json_rpc(
            &self,
            _context: XcodeMcpBackendRequestContext,
            _request: serde_json::Value,
        ) -> Result<serde_json::Value> {
            Ok(serde_json::json!({"jsonrpc":"2.0","result":{}}))
        }
    }

    struct RecordingBackend {
        released: Mutex<Vec<String>>,
        session_count: AtomicUsize,
    }

    #[async_trait]
    impl XcodeMcpBackend for RecordingBackend {
        async fn forward_json_rpc(
            &self,
            _context: XcodeMcpBackendRequestContext,
            _request: serde_json::Value,
        ) -> Result<serde_json::Value> {
            Ok(serde_json::json!({"jsonrpc":"2.0","result":{}}))
        }

        async fn release_lease(&self, lease_id: &str) -> Result<()> {
            self.released.lock().await.push(lease_id.to_string());
            Ok(())
        }

        async fn active_backend_session_count(&self) -> Option<usize> {
            Some(self.session_count.load(Ordering::Acquire))
        }
    }

    #[tokio::test]
    async fn observation_persistence_failure_degrades_broker_health() {
        let pool = XcodeMcpBridgePool::new_with_sink_and_backend(
            XcodeMcpBridgePoolConfig::default(),
            Arc::new(FailingObservationSink),
            Arc::new(NoopBackend),
        );

        pool.record_observation(
            Some(AgentExecutionId::new()),
            pool.lease_observation(
                "lease-fixture".to_string(),
                "http://127.0.0.1:0/xcode-mcp/lease-fixture".to_string(),
                None,
                "reserved",
                None,
                "reserved",
                Some(0),
            ),
        )
        .await;

        let health = pool.health_snapshot().await;
        assert_eq!(health.state, XcodeBrokerHealthState::Degraded);
        assert_eq!(health.reason_code, "xcode_observation_persist_failed");
        assert!(!health.can_acquire_new_xcode_leases);
        assert_eq!(health.active_lease_count, 0);
        assert_eq!(health.initialize_queue_depth, 0);
        assert!(!health.last_transition_at.is_empty());
        assert!(health.operator_message.contains("observation persistence"));
        assert_eq!(health.observation_persistence_failures, 1);
        assert!(health.backend_available);
    }

    #[tokio::test]
    async fn stale_active_leases_degrade_broker_health_with_helper_metrics() {
        let backend = Arc::new(RecordingBackend {
            released: Mutex::new(Vec::new()),
            session_count: AtomicUsize::new(3),
        });
        let pool = XcodeMcpBridgePool::new_with_sink_and_backend(
            XcodeMcpBridgePoolConfig::default(),
            Arc::new(NoopXcodeRuntimeObservationSink),
            backend,
        );
        let now = Instant::now();
        pool.state.lock().await.leases.insert(
            "lease-stale".to_string(),
            LeaseRecord {
                run_id: RunId::new(),
                agent_execution_id: None,
                endpoint: "http://127.0.0.1:0/xcode-mcp/lease-stale".to_string(),
                authorization_hash: hash_secret("token"),
                state: XcodeMcpLeaseState::Active,
                last_activity_at: now
                    - XCODE_MCP_ACTIVE_LEASE_IDLE_TIMEOUT
                    - Duration::from_secs(1),
                first_connect_deadline: now + Duration::from_secs(60),
                mcp_policy: BrokerMcpPolicy::allow_all(),
                headless_binding: None,
            },
        );

        let health = pool.health_snapshot().await;

        assert_eq!(health.state, XcodeBrokerHealthState::Degraded);
        assert_eq!(health.reason_code, "xcode_mcp_stale_leases");
        assert_eq!(health.stale_lease_count, 1);
        assert_eq!(health.backend_session_count, 3);
        assert_eq!(health.helper_cleanup_reaped_leases_total, 0);
        assert!(!health.can_acquire_new_xcode_leases);
    }

    #[tokio::test]
    async fn cleanup_idle_active_leases_releases_backend_and_tracks_reaped_total() {
        let backend = Arc::new(RecordingBackend {
            released: Mutex::new(Vec::new()),
            session_count: AtomicUsize::new(1),
        });
        let pool = XcodeMcpBridgePool::new_with_sink_and_backend(
            XcodeMcpBridgePoolConfig::default(),
            Arc::new(NoopXcodeRuntimeObservationSink),
            backend.clone(),
        );
        let now = Instant::now();
        pool.state.lock().await.leases.insert(
            "lease-stale".to_string(),
            LeaseRecord {
                run_id: RunId::new(),
                agent_execution_id: None,
                endpoint: "http://127.0.0.1:0/xcode-mcp/lease-stale".to_string(),
                authorization_hash: hash_secret("token"),
                state: XcodeMcpLeaseState::Active,
                last_activity_at: now - Duration::from_secs(60),
                first_connect_deadline: now + Duration::from_secs(60),
                mcp_policy: BrokerMcpPolicy::allow_all(),
                headless_binding: None,
            },
        );

        let cleaned = pool
            .cleanup_idle_active_leases_older_than(Duration::from_secs(30))
            .await
            .unwrap();

        assert_eq!(cleaned, vec!["lease-stale".to_string()]);
        assert_eq!(pool.active_lease_count().await, 0);
        assert_eq!(
            backend.released.lock().await.as_slice(),
            ["lease-stale".to_string()]
        );
        let health = pool.health_snapshot().await;
        assert_eq!(health.stale_lease_count, 0);
        assert_eq!(health.helper_cleanup_reaped_leases_total, 1);
    }
}
