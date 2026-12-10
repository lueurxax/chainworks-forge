use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::RwLock;

use anyhow::{bail, Result};
use domain::agent::AgentStatus;
use domain::provider::ProviderFamily;
use domain::xcode_runtime::{
    McpBrokerObservation, XcodeRuntimeFailureClass, XcodeRuntimeObservationUpdate, XcodeShimEvent,
    XcodeShimRuntimeAttachedEvent,
};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::adapters::antigravity::AntigravityAdapter;
use crate::adapters::claude::ClaudeAgentAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::ollama_text::OllamaTextAdapter;
use crate::adapters::{
    AcpAdapter, AcpLaunchObserver, AcpProviderLaunchGate, LaunchResourceGuard,
    NoopAcpProviderLaunchGate, ProviderCapabilityCache, ProviderSessionResurrectionCapability,
    XcodeShimLaunchRuntime,
};
use crate::session::{
    AcpSessionCloseBehavior, AcpSessionHandle, ProviderSessionStoreArchiveContext,
};
use crate::xcode_headless_runtime::{
    HeadlessPreparationInput, HeadlessRuntime, PreparedXcodeInvocation,
};
use crate::{
    AcpPromptProgressSink, ExecutionRequest, ExecutionResult, NoopAcpPromptProgressSink,
    NoopXcodeRuntimeObservationSink, XcodeEffectJournal, XcodeRuntimeObservationSink,
    XcodeShimGrantStore,
};

#[derive(Debug)]
pub struct BrokeredXcodeLeaseAttachment {
    pub request: ExecutionRequest,
    pub lease_ids: Vec<String>,
}

impl BrokeredXcodeLeaseAttachment {
    pub fn new(request: ExecutionRequest) -> Self {
        Self {
            request,
            lease_ids: Vec::new(),
        }
    }
}

#[async_trait::async_trait]
pub trait XcodeBrokerLeaseAttacher: Send + Sync {
    async fn attach_brokered_xcode_leases(
        &self,
        req: &ExecutionRequest,
    ) -> Result<BrokeredXcodeLeaseAttachment>;

    async fn warm_up_brokered_xcode_leases(&self, _lease_ids: &[String]) -> Result<()> {
        Ok(())
    }

    async fn release_brokered_xcode_leases(&self, _lease_ids: &[String]) -> Result<()> {
        Ok(())
    }

    async fn rebind_brokered_xcode_leases(
        &self,
        lease_ids: &[String],
        _req: &ExecutionRequest,
    ) -> Result<()> {
        if !lease_ids.is_empty() {
            bail!("headless_lease_rebind_unsupported");
        }
        Ok(())
    }
}

pub struct NoopXcodeBrokerLeaseAttacher;

#[async_trait::async_trait]
impl XcodeBrokerLeaseAttacher for NoopXcodeBrokerLeaseAttacher {
    async fn attach_brokered_xcode_leases(
        &self,
        req: &ExecutionRequest,
    ) -> Result<BrokeredXcodeLeaseAttachment> {
        if let Some(intent) = req.brokered_xcode_intents().into_iter().next() {
            bail!(
                "ACP: brokered Xcode MCP intent '{}' must be converted to an HTTP lease before session/new",
                intent.runtime_id
            );
        }
        Ok(BrokeredXcodeLeaseAttachment::new(req.clone()))
    }
}

#[derive(Clone)]
struct BrokeredXcodeLeaseCleanup {
    attacher: Arc<dyn XcodeBrokerLeaseAttacher>,
    lease_ids: Vec<String>,
}

/// Manages ACP provider adapters and owns any live reusable sessions.
pub struct AcpRuntimeManager {
    adapters: HashMap<String, Arc<dyn AcpAdapter>>,
    live_sessions: Mutex<HashMap<String, AcpSessionHandle>>,
    live_xcode_leases: Mutex<HashMap<String, BrokeredXcodeLeaseCleanup>>,
    provider_capability_cache: ProviderCapabilityCache,
    prompt_progress_sink: RwLock<Arc<dyn AcpPromptProgressSink>>,
    provider_launch_gate: RwLock<Arc<dyn AcpProviderLaunchGate>>,
    xcode_runtime_observation_sink: RwLock<Arc<dyn XcodeRuntimeObservationSink>>,
    xcode_broker_lease_attacher: RwLock<Arc<dyn XcodeBrokerLeaseAttacher>>,
    xcode_shim_runtime: RwLock<Option<XcodeShimRuntimeConfig>>,
    headless_xcode_runtime: RwLock<Option<Arc<HeadlessRuntime>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpLiveSessionProcessBinding {
    pub child_pid: u32,
    pub process_group_id: u32,
}

#[derive(Clone, Debug)]
pub struct ProviderSessionResurrectionAttachResult {
    pub provider: String,
    pub adapter_id: String,
    pub adapter_capability_version: String,
    pub requested_provider_session_id: String,
    pub actual_provider_session_id: String,
    pub identity_proof_source: String,
    pub identity_proof_observed_at: String,
    pub session_generation_id: String,
    pub managed_child_pid: Option<u32>,
    pub managed_process_group_id: Option<u32>,
}

fn provider_session_id_ref(provider_session_id: &str) -> String {
    format!(
        "sha256:{:x}",
        Sha256::digest(provider_session_id.as_bytes())
    )
}

fn provider_session_identity_mismatch_message(
    context: &str,
    expected: &str,
    actual: &str,
) -> String {
    format!(
        "{context}: expected_ref '{}', actual_ref '{}'",
        provider_session_id_ref(expected),
        provider_session_id_ref(actual)
    )
}

#[derive(Clone)]
struct XcodeShimRuntimeConfig {
    store: Arc<dyn XcodeShimGrantStore>,
    socket_path: String,
    shim_dir: String,
}
// boundary-no-op: Provider retirement changes no API principal, authorization or audit contract.
fn reject_retired_provider(provider: &str) -> Result<()> {
    if let Ok(family) = ProviderFamily::resolve(provider) {
        if !family.is_admitted_for_new_runs() {
            bail!("No adapter registered for provider '{}'", family.as_str());
        }
    }
    Ok(())
}

fn canonical_acp_provider(provider: &str) -> String {
    ProviderFamily::canonicalize_known_alias(provider).unwrap_or_else(|| provider.to_string())
}

impl AcpRuntimeManager {
    /// Create a manager with the supported live ACP and bounded local text adapters.
    pub fn new() -> Self {
        let mut adapters: HashMap<String, Arc<dyn AcpAdapter>> = HashMap::new();

        let claude = Arc::new(ClaudeAgentAdapter::new()) as Arc<dyn AcpAdapter>;
        let codex = Arc::new(CodexAdapter::new()) as Arc<dyn AcpAdapter>;
        let antigravity = Arc::new(AntigravityAdapter::new()) as Arc<dyn AcpAdapter>;

        adapters.insert(claude.provider_name().to_string(), claude);
        adapters.insert(codex.provider_name().to_string(), codex);
        adapters.insert(antigravity.provider_name().to_string(), antigravity);
        let ollama = Arc::new(OllamaTextAdapter::default()) as Arc<dyn AcpAdapter>;
        adapters.insert(ollama.provider_name().to_string(), ollama);

        info!(
            registered_providers = ?adapters.keys().collect::<Vec<_>>(),
            "AcpRuntimeManager initialised"
        );

        Self {
            adapters,
            live_sessions: Mutex::new(HashMap::new()),
            live_xcode_leases: Mutex::new(HashMap::new()),
            provider_capability_cache: ProviderCapabilityCache::default(),
            prompt_progress_sink: RwLock::new(Arc::new(NoopAcpPromptProgressSink)),
            provider_launch_gate: RwLock::new(Arc::new(NoopAcpProviderLaunchGate)),
            xcode_runtime_observation_sink: RwLock::new(Arc::new(NoopXcodeRuntimeObservationSink)),
            xcode_broker_lease_attacher: RwLock::new(Arc::new(NoopXcodeBrokerLeaseAttacher)),
            xcode_shim_runtime: RwLock::new(None),
            headless_xcode_runtime: RwLock::new(None),
        }
    }

    /// Retrieve a shared reference to the adapter for the given provider name.
    pub fn get_adapter(&self, provider: &str) -> Option<Arc<dyn AcpAdapter>> {
        let provider = canonical_acp_provider(provider);
        self.adapters.get(&provider).cloned()
    }

    pub fn set_xcode_runtime_observation_sink(&self, sink: Arc<dyn XcodeRuntimeObservationSink>) {
        let mut guard = self
            .xcode_runtime_observation_sink
            .write()
            .expect("xcode runtime observation sink lock poisoned");
        *guard = sink;
    }

    pub fn set_prompt_progress_sink(&self, sink: Arc<dyn AcpPromptProgressSink>) {
        let mut guard = self
            .prompt_progress_sink
            .write()
            .expect("prompt progress sink lock poisoned");
        *guard = sink;
    }

    pub fn set_provider_launch_gate(&self, gate: Arc<dyn AcpProviderLaunchGate>) {
        let mut guard = self
            .provider_launch_gate
            .write()
            .expect("provider launch gate lock poisoned");
        *guard = gate;
    }

    fn prompt_progress_sink(&self) -> Arc<dyn AcpPromptProgressSink> {
        self.prompt_progress_sink
            .read()
            .expect("prompt progress sink lock poisoned")
            .clone()
    }

    fn provider_launch_gate(&self) -> Arc<dyn AcpProviderLaunchGate> {
        self.provider_launch_gate
            .read()
            .expect("provider launch gate lock poisoned")
            .clone()
    }

    pub fn xcode_runtime_observation_sink(&self) -> Arc<dyn XcodeRuntimeObservationSink> {
        self.xcode_runtime_observation_sink
            .read()
            .expect("xcode runtime observation sink lock poisoned")
            .clone()
    }

    pub fn set_xcode_broker_lease_attacher(&self, attacher: Arc<dyn XcodeBrokerLeaseAttacher>) {
        let mut guard = self
            .xcode_broker_lease_attacher
            .write()
            .expect("xcode broker lease attacher lock poisoned");
        *guard = attacher;
    }

    pub fn set_headless_xcode_runtime(&self, runtime: Arc<HeadlessRuntime>) {
        *self
            .headless_xcode_runtime
            .write()
            .expect("headless runtime lock poisoned") = Some(runtime);
    }

    pub fn headless_xcode_enabled(&self) -> bool {
        self.headless_xcode_runtime().is_some()
    }

    fn headless_xcode_runtime(&self) -> Option<Arc<HeadlessRuntime>> {
        self.headless_xcode_runtime
            .read()
            .expect("headless runtime lock poisoned")
            .clone()
    }

    pub async fn prepare_headless_xcode(
        &self,
        input: HeadlessPreparationInput,
        journal: Arc<dyn XcodeEffectJournal>,
    ) -> Result<PreparedXcodeInvocation> {
        ensure_xcode_admission_enabled()?;
        self.headless_xcode_runtime()
            .ok_or_else(|| anyhow::anyhow!("headless_runtime_unavailable"))?
            .prepare(input, journal)
            .await
    }

    pub fn commit_headless_xcode(
        &self,
        prepared: &PreparedXcodeInvocation,
        req: &ExecutionRequest,
    ) -> Result<()> {
        self.headless_xcode_runtime()
            .ok_or_else(|| anyhow::anyhow!("headless_runtime_unavailable"))?
            .commit(prepared, req)
    }

    pub fn set_xcode_shim_runtime(
        &self,
        store: Arc<dyn XcodeShimGrantStore>,
        socket_path: impl Into<String>,
        shim_dir: impl Into<String>,
    ) {
        let mut guard = self
            .xcode_shim_runtime
            .write()
            .expect("xcode shim runtime lock poisoned");
        *guard = Some(XcodeShimRuntimeConfig {
            store,
            socket_path: socket_path.into(),
            shim_dir: shim_dir.into(),
        });
    }

    async fn adapter_for(&self, provider: &str) -> Result<Arc<dyn AcpAdapter>> {
        let provider = canonical_acp_provider(provider);
        reject_retired_provider(&provider)?;
        self.adapters
            .get(&provider)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No adapter registered for provider '{provider}'"))
    }

    async fn live_session(&self, generation_id: &str) -> Result<AcpSessionHandle> {
        let session = { self.live_sessions.lock().await.get(generation_id).cloned() };
        let Some(session) = session else {
            bail!("No live ACP session registered for generation id '{generation_id}'");
        };
        if session.is_live().await {
            return Ok(session);
        }
        self.live_sessions.lock().await.remove(generation_id);
        let cleanup = self.live_xcode_leases.lock().await.remove(generation_id);
        self.release_xcode_leases(cleanup).await;
        bail!("No live ACP session registered for generation id '{generation_id}'")
    }

    pub async fn has_live_session(
        &self,
        generation_id: &str,
        provider_session_id: Option<&str>,
    ) -> bool {
        let session = {
            let sessions = self.live_sessions.lock().await;
            sessions.get(generation_id).cloned()
        };
        let Some(session) = session else {
            return false;
        };
        if !session.is_live().await {
            self.live_sessions.lock().await.remove(generation_id);
            let cleanup = self.live_xcode_leases.lock().await.remove(generation_id);
            self.release_xcode_leases(cleanup).await;
            return false;
        }
        match provider_session_id {
            Some(expected) => session.provider_session_id().await == expected,
            None => true,
        }
    }

    pub async fn live_session_process_binding(
        &self,
        generation_id: &str,
    ) -> Option<AcpLiveSessionProcessBinding> {
        let session = {
            let sessions = self.live_sessions.lock().await;
            sessions.get(generation_id).cloned()
        }?;
        if !session.is_live().await {
            self.live_sessions.lock().await.remove(generation_id);
            let cleanup = self.live_xcode_leases.lock().await.remove(generation_id);
            self.release_xcode_leases(cleanup).await;
            return None;
        }
        let child_pid = session.child_pid().await?;
        Some(AcpLiveSessionProcessBinding {
            child_pid,
            // ACP adapters launch children into a fresh process group with the
            // child pid as pgid, so recording both values makes recovery
            // explicit without probing arbitrary processes by command line.
            process_group_id: child_pid,
        })
    }

    /// Start a fresh ACP session and keep it alive if requested.
    pub async fn start_session(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        self.start_session_with_launch_observer(req, None).await
    }

    async fn start_session_with_launch_observer(
        &self,
        mut req: ExecutionRequest,
        launch_observer: Option<Arc<dyn AcpLaunchObserver>>,
    ) -> Result<ExecutionResult> {
        ensure_request_xcode_admission_enabled(&req)?;
        req.execution_root()?;
        crate::input_context::bind_request_manifest(&mut req)?;
        req.provider = canonical_acp_provider(&req.provider);
        let provider = req.provider.clone();
        let adapter = self.adapter_for(&provider).await?;
        if let Some(model) = adapter.bounded_ollama_text() {
            let observer = launch_observer.as_deref().ok_or_else(|| {
                anyhow::anyhow!("provider_process_launch_unobservable: bounded model API requires an observer")
            })?;
            return model.execute_observed(req, observer).await;
        }
        info!(
            provider = %provider,
            run_id = %req.run_id,
            stage_id = %req.stage_id,
            "AcpRuntimeManager: starting session"
        );

        let opened = match self
            .open_ordered_session_with_launch_observer(adapter.clone(), &req, launch_observer.clone())
            .await
        {
            Ok(opened) => opened,
            Err(err)
                if req.brokered_xcode_intents().is_empty()
                    && err
                        .to_string()
                        .contains("does not provide process launch specs") =>
            {
                if let Some(observer) = launch_observer {
                    if !adapter.is_in_process_fixture() {
                        return Err(err.context("provider_process_launch_unobservable"));
                    }
                    observer.in_process_fixture_admitted().await?;
                }
                crate::prompt_observation::sending();
                let result = adapter.execute(req).await;
                crate::prompt_observation::finished();
                // Some direct adapters can restore an existing submission without
                // issuing a new prompt. Only concrete provider observations can
                // confirm an otherwise opaque adapter dispatch.
                let receipt = match &result {
                    Ok(response) => response.runtime_receipt.as_ref(),
                    Err(error) => crate::runtime_receipt_from_error(error),
                };
                let send_on_receipt = receipt.is_some_and(|r| r.handshake.prompt_sent_at_ms.is_some());
                let provider_usage = result.as_ref().is_ok_and(|response| {
                    response.acp_prompt_duration_ms.is_some() ||
                    response.usage.as_ref().is_some_and(|usage| {
                        usage.input_tokens.is_some() || usage.output_tokens.is_some()
                            || usage.cached_input_tokens.is_some() || usage.cost_cents.is_some()
                    })
                });
                if send_on_receipt || provider_usage {
                    crate::prompt_observation::sent(crate::prompt_observation::SendEvidence::AdapterResult).await;
                }
                return result;
            }
            Err(err) => return Err(err),
        };
        let session = opened.session;
        let session_req = opened.session_req;
        let mut lease_cleanup = opened.lease_cleanup;
        if let Some(expected_provider_session_id) = req.provider_session_id.as_deref() {
            let actual_provider_session_id = session.provider_session_id().await;
            if actual_provider_session_id != expected_provider_session_id {
                let _ = session
                    .close_with_behavior(AcpSessionCloseBehavior::Delete)
                    .await;
                self.release_xcode_leases(lease_cleanup.take()).await;
                bail!(
                    "{}",
                    provider_session_identity_mismatch_message(
                        "ACP provider_session_id mismatch before prompt",
                        expected_provider_session_id,
                        &actual_provider_session_id,
                    )
                );
            }
        }
        let registered_generation_id = req.session_generation_id.clone();
        if let Some(generation_id) = registered_generation_id.as_ref() {
            self.live_sessions
                .lock()
                .await
                .insert(generation_id.clone(), session.clone());
            if let Some(cleanup) = lease_cleanup.clone() {
                self.live_xcode_leases
                    .lock()
                    .await
                    .insert(generation_id.clone(), cleanup);
            }
        }

        let mut result = match session
            .prompt_with_progress_sink(&session_req, self.prompt_progress_sink())
            .await
        {
            Ok(result) => result,
            Err(err) => {
                let cleanup = match registered_generation_id.as_ref() {
                    Some(generation_id) => {
                        self.live_xcode_leases.lock().await.remove(generation_id)
                    }
                    None => lease_cleanup,
                };
                if let Some(generation_id) = registered_generation_id.as_ref() {
                    self.live_sessions.lock().await.remove(generation_id);
                }
                let provider_session_id = session.provider_session_id().await;
                let _ = session
                    .close_with_behavior(AcpSessionCloseBehavior::ArchiveFailure(
                        archive_context_for_runtime_manager_request(
                            &req,
                            registered_generation_id.as_deref(),
                            Some(provider_session_id),
                            "acp_prompt_error",
                        ),
                    ))
                    .await;
                self.release_xcode_leases(cleanup).await;
                return Err(err);
            }
        };
        let capture_context = archive_context_for_runtime_manager_request(
            &req,
            registered_generation_id.as_deref(),
            result.provider_session_id.clone(),
            "pending_settlement",
        );
        match session
            .stage_provider_session_store_for_outcome(&capture_context)
            .await
        {
            Ok(capture) => result.provider_session_store_capture = capture,
            Err(error) => warn!(
                provider = %req.provider,
                run_id = %req.run_id,
                stage_id = %req.stage_id,
                error = %error,
                "Failed to stage ACP provider session store for settlement"
            ),
        }
        let mut keep_session_alive =
            should_keep_session_alive_after_prompt(req.keep_session_alive, &result.status);
        if keep_session_alive && result.status == AgentStatus::Failed && !session.is_live().await {
            keep_session_alive = false;
        }
        if keep_session_alive {
            let generation_id = req.session_generation_id.clone().ok_or_else(|| {
                anyhow::anyhow!("keep_session_alive requested without session_generation_id")
            })?;
            result.session_generation_id = Some(generation_id);
            result.reused_existing_session = false;
            result.runtime_tool_path_preflight_json = None;
            self.record_xcode_prompt_observations(&session_req, &result)
                .await;
            return Ok(result);
        }

        let cleanup = match registered_generation_id.as_ref() {
            Some(generation_id) => self.live_xcode_leases.lock().await.remove(generation_id),
            None => lease_cleanup,
        };
        if let Some(generation_id) = registered_generation_id.as_ref() {
            self.live_sessions.lock().await.remove(generation_id);
        }
        let close_result = session
            .close_with_behavior(AcpSessionCloseBehavior::Delete)
            .await;
        self.release_xcode_leases(cleanup).await;
        result.close_diagnostic = close_result?.diagnostic;
        result.session_generation_id = None;
        result.reused_existing_session = false;
        result.runtime_tool_path_preflight_json = None;
        self.record_xcode_prompt_observations(&session_req, &result)
            .await;
        Ok(result)
    }

    pub async fn provider_session_resurrection_capability(
        &self,
        provider: &str,
    ) -> Result<Option<ProviderSessionResurrectionCapability>> {
        let provider = canonical_acp_provider(provider);
        let adapter = self.adapter_for(&provider).await?;
        Ok(adapter.provider_session_resurrection_capability())
    }

    pub async fn attach_provider_session_for_resurrection(
        &self,
        req: ExecutionRequest,
    ) -> Result<ProviderSessionResurrectionAttachResult> {
        self.attach_provider_session_for_resurrection_with_launch_observer(req, None)
            .await
    }

    pub async fn attach_provider_session_for_resurrection_with_launch_observer(
        &self,
        mut req: ExecutionRequest,
        launch_observer: Option<Arc<dyn AcpLaunchObserver>>,
    ) -> Result<ProviderSessionResurrectionAttachResult> {
        ensure_request_xcode_admission_enabled(&req)?;
        req.execution_root()?;
        crate::input_context::bind_request_manifest(&mut req)?;
        req.provider = canonical_acp_provider(&req.provider);
        let provider = req.provider.clone();
        let adapter = self.adapter_for(&provider).await?;
        let capability = adapter
            .provider_session_resurrection_capability()
            .filter(|capability| {
                capability.attach_resume_supported && capability.identity_proof_supported
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "provider_session_resurrection_unsupported: adapter '{}' does not support provider-session resurrection",
                    provider
                )
            })?;
        let requested_provider_session_id = req
            .provider_session_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("provider_session_id_required"))?;
        let session_generation_id = req.session_generation_id.clone().ok_or_else(|| {
            anyhow::anyhow!("session_generation_id_required_for_resurrection_attach")
        })?;

        info!(
            provider = %provider,
            run_id = %req.run_id,
            stage_id = %req.stage_id,
            session_generation_id = %session_generation_id,
            requested_provider_session_ref = %provider_session_id_ref(&requested_provider_session_id),
            "AcpRuntimeManager: attaching provider session for resurrection"
        );

        let opened = self
            .open_ordered_session_with_launch_observer(adapter, &req, launch_observer)
            .await?;
        let actual_provider_session_id = opened.session.provider_session_id().await;
        if actual_provider_session_id != requested_provider_session_id {
            let _ = opened
                .session
                .close_with_behavior(AcpSessionCloseBehavior::Delete)
                .await;
            self.release_xcode_leases(opened.lease_cleanup).await;
            bail!(
                "{}",
                provider_session_identity_mismatch_message(
                    "provider_session_resurrection_identity_mismatch",
                    &requested_provider_session_id,
                    &actual_provider_session_id,
                )
            );
        }

        let managed_child_pid = opened.session.child_pid().await;
        let managed_process_group_id = managed_child_pid;
        self.live_sessions
            .lock()
            .await
            .insert(session_generation_id.clone(), opened.session);
        if let Some(cleanup) = opened.lease_cleanup {
            self.live_xcode_leases
                .lock()
                .await
                .insert(session_generation_id.clone(), cleanup);
        }

        Ok(ProviderSessionResurrectionAttachResult {
            provider,
            adapter_id: capability.adapter_id,
            adapter_capability_version: capability.capability_version,
            requested_provider_session_id,
            actual_provider_session_id,
            identity_proof_source: capability.identity_proof_source,
            identity_proof_observed_at: chrono::Utc::now().to_rfc3339(),
            session_generation_id,
            managed_child_pid,
            managed_process_group_id,
        })
    }

    async fn open_ordered_session_with_launch_observer(
        &self,
        adapter: Arc<dyn AcpAdapter>,
        req: &ExecutionRequest,
        launch_observer: Option<Arc<dyn AcpLaunchObserver>>,
    ) -> Result<OpenedAcpSession> {
        let mut resources = LaunchResourceGuard::default();
        let mut launch_spec = adapter.prepare_launch_spec(req, &mut resources)?;
        launch_spec.provider_launch_gate = Some(self.provider_launch_gate());
        launch_spec.apply_chainworks_meta_root_env(req);
        launch_spec.apply_chainworks_rust_cache_env();
        let runtime_profile_id = req
            .brokered_xcode_intents()
            .into_iter()
            .find_map(|intent| intent.runtime_profile_id.as_deref());
        launch_spec.record_capability_fingerprint(runtime_profile_id, None);

        adapter
            .ensure_brokered_xcode_http_capability(
                req,
                &launch_spec,
                &self.provider_capability_cache,
            )
            .await?;

        let attacher = self
            .xcode_broker_lease_attacher
            .read()
            .expect("xcode broker lease attacher lock poisoned")
            .clone();
        let attachment = attacher.attach_brokered_xcode_leases(req).await?;
        let lease_cleanup = (!attachment.lease_ids.is_empty()).then(|| BrokeredXcodeLeaseCleanup {
            attacher: attacher.clone(),
            lease_ids: attachment.lease_ids.clone(),
        });
        let mut session_req = attachment.request;
        if session_req.provider_runtime_home.is_none() {
            session_req.provider_runtime_home = launch_spec
                .provider_runtime_home
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned());
        }
        self.attach_xcode_shim_runtime_if_needed(&session_req, &mut launch_spec)
            .await?;

        if let Err(err) = adapter.reject_unconverted_broker_intents(&session_req) {
            self.release_xcode_leases(lease_cleanup).await;
            return Err(err);
        }

        if let Err(err) = attacher
            .warm_up_brokered_xcode_leases(&attachment.lease_ids)
            .await
        {
            self.release_xcode_leases(lease_cleanup).await;
            return Err(err);
        }

        let session_new_spec = match adapter.prepare_session_new_spec(&session_req) {
            Ok(spec) => spec,
            Err(err) => {
                self.release_xcode_leases(lease_cleanup).await;
                return Err(err);
            }
        };
        // P066 T20: Prepare Go session-scoped toolchain mapping root if enabled.
        // The root is registered with the LaunchResourceGuard so it is removed on
        // session startup failure (before resources.commit()) AND on session close
        // (via AcpSession::close → cleanup_paths).
        if req.toolchain_go_scope_enabled {
            let Some(toolchain_home) = req.toolchain_home.as_deref() else {
                self.release_xcode_leases(lease_cleanup).await;
                return Err(anyhow::anyhow!(
                    "toolchain_mapping_setup_failed for Go session scope: missing toolchain_home"
                ));
            };
            let Some(session_gen_id) = req.session_generation_id.as_deref() else {
                self.release_xcode_leases(lease_cleanup).await;
                return Err(anyhow::anyhow!(
                    "toolchain_mapping_setup_failed for Go session scope: missing session_generation_id"
                ));
            };

            match crate::toolchain_mapper::prepare_toolchain_mapping(
                Path::new(toolchain_home),
                crate::toolchain_mapper::ToolchainFamily::Go,
                session_gen_id,
                crate::toolchain_mapper::DEFAULT_MIN_FREE_BYTES,
            ) {
                Ok(result) => {
                    // Register root for cleanup on session failure or close.
                    resources.add_cleanup_path(result.root.clone());
                    // Inject Go env vars into the process launch spec.
                    for (k, v) in result.env_vars {
                        launch_spec.env.push((k, v));
                    }
                }
                Err(err) => {
                    // Fail-closed: setup failure prevents session launch.
                    self.release_xcode_leases(lease_cleanup).await;
                    return Err(anyhow::anyhow!(
                        "toolchain_mapping_setup_failed for Go session scope: {}",
                        err.reason.as_str()
                    ));
                }
            }
        }
        launch_spec.cleanup_paths.extend(resources.commit());
        let session = match adapter
            .open_session_with_specs_and_launch_observer(
                &session_req,
                launch_spec,
                session_new_spec,
                launch_observer,
            )
            .await
        {
            Ok(session) => session,
            Err(err) => {
                self.release_xcode_leases(lease_cleanup).await;
                return Err(err);
            }
        };
        Ok(OpenedAcpSession {
            session,
            session_req,
            lease_cleanup,
        })
    }

    async fn attach_xcode_shim_runtime_if_needed(
        &self,
        req: &ExecutionRequest,
        launch_spec: &mut crate::adapters::AcpLaunchSpec,
    ) -> Result<()> {
        if !req.xcode_shim_injection_signal && !req.requires_xcode_host_execution {
            return Ok(());
        }
        ensure_xcode_admission_enabled()?;
        let config = self
            .xcode_shim_runtime
            .read()
            .expect("xcode shim runtime lock poisoned")
            .clone()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "p051_xcode_shim_runtime_unavailable: provider requested Xcode shim injection but daemon did not configure a shim socket"
                )
            })?;
        let token_id = uuid::Uuid::new_v4().to_string();
        let token_secret = uuid::Uuid::new_v4().to_string();
        let lease_id = format!("xcode-shim-{token_id}");
        if let Some(invocation_id) = req.agent_execution_id {
            config
                .store
                .bind_xcode_shim_invocation(&token_id, invocation_id);
        }
        launch_spec.attach_xcode_shim_runtime(XcodeShimLaunchRuntime {
            token_id: token_id.clone(),
            token_secret,
            lease_id: lease_id.clone(),
            socket_path: config.socket_path,
            shim_dir: config.shim_dir,
            workspace_root: req.execution_root()?.to_owned(),
            agent_execution_id: req.agent_execution_id,
            store: config.store,
        });
        if let Some(agent_execution_id) = req.agent_execution_id {
            let runtime = launch_spec
                .xcode_shim_runtime
                .as_ref()
                .expect("xcode shim runtime just attached");
            let reason = if req.requires_xcode_host_execution {
                "requires_xcode_host_execution"
            } else {
                "xcode_shim_injection_signal"
            };
            let update = XcodeRuntimeObservationUpdate::XcodeShimEvent(
                XcodeShimEvent::ShimRuntimeAttached(XcodeShimRuntimeAttachedEvent {
                    ts: chrono::Utc::now(),
                    source: "xcode_shim_runtime".to_string(),
                    reason: reason.to_string(),
                    lease_id,
                    shim_dir: runtime.shim_dir.clone(),
                    socket_path: runtime.socket_path.clone(),
                    workspace_root: runtime.workspace_root.clone(),
                    agent_execution_id: Some(agent_execution_id.to_string()),
                }),
            );
            self.xcode_runtime_observation_sink()
                .append_xcode_runtime_observation(agent_execution_id, update)
                .await?;
        }
        Ok(())
    }

    async fn release_xcode_leases(&self, cleanup: Option<BrokeredXcodeLeaseCleanup>) {
        let Some(cleanup) = cleanup else {
            return;
        };
        if let Err(err) = cleanup
            .attacher
            .release_brokered_xcode_leases(&cleanup.lease_ids)
            .await
        {
            warn!(
                error = %err,
                lease_count = cleanup.lease_ids.len(),
                "Failed to release brokered Xcode MCP leases"
            );
        }
    }

    /// Prompt an existing live ACP session by generation id.
    pub async fn prompt_session(
        &self,
        session_generation_id: &str,
        mut req: ExecutionRequest,
    ) -> Result<ExecutionResult> {
        ensure_request_xcode_admission_enabled(&req)?;
        // Host execution tokens are invocation-scoped; keep canonical gate sessions fresh.
        if req.xcode_shim_injection_signal || req.requires_xcode_host_execution {
            bail!("headless_shim_reuse_requires_fresh_session");
        }
        req.execution_root()?;
        crate::input_context::bind_request_manifest(&mut req)?;
        let session = self.live_session(session_generation_id).await?;
        if let Some(expected_provider_session_id) = req.provider_session_id.as_deref() {
            let actual_provider_session_id = session.provider_session_id().await;
            if actual_provider_session_id != expected_provider_session_id {
                return Err(anyhow::anyhow!(
                    "{} for generation id '{}'",
                    provider_session_identity_mismatch_message(
                        "Live ACP session provider_session_id mismatch",
                        expected_provider_session_id,
                        &actual_provider_session_id,
                    ),
                    session_generation_id
                ));
            }
        }
        let lease_cleanup = self
            .live_xcode_leases
            .lock()
            .await
            .get(session_generation_id)
            .cloned();
        if self.headless_xcode_enabled()
            && req.session_generation_id.as_deref() != Some(session_generation_id)
        {
            bail!("headless_generation_mismatch");
        }
        reject_retired_provider(&req.provider)?;
        if let Some(cleanup) = lease_cleanup {
            cleanup
                .attacher
                .rebind_brokered_xcode_leases(&cleanup.lease_ids, &req)
                .await?;
        } else if self.headless_xcode_enabled() && !req.brokered_xcode_intents().is_empty() {
            bail!("headless_reuse_lease_missing");
        }
        info!(
            provider = %req.provider,
            run_id = %req.run_id,
            stage_id = %req.stage_id,
            session_generation_id = %session_generation_id,
            "AcpRuntimeManager: reusing live session"
        );

        let mut result = match session
            .prompt_with_progress_sink(&req, self.prompt_progress_sink())
            .await
        {
            Ok(result) => result,
            Err(err) => {
                self.live_sessions
                    .lock()
                    .await
                    .remove(session_generation_id);
                let cleanup = self
                    .live_xcode_leases
                    .lock()
                    .await
                    .remove(session_generation_id);
                let provider_session_id = session.provider_session_id().await;
                let _ = session
                    .close_with_behavior(AcpSessionCloseBehavior::ArchiveFailure(
                        archive_context_for_runtime_manager_request(
                            &req,
                            Some(session_generation_id),
                            Some(provider_session_id),
                            "acp_prompt_error",
                        ),
                    ))
                    .await;
                self.release_xcode_leases(cleanup).await;
                return Err(err);
            }
        };
        result.session_generation_id = Some(session_generation_id.to_string());
        result.reused_existing_session = true;
        let capture_context = archive_context_for_runtime_manager_request(
            &req,
            Some(session_generation_id),
            result.provider_session_id.clone(),
            "pending_settlement",
        );
        match session
            .stage_provider_session_store_for_outcome(&capture_context)
            .await
        {
            Ok(capture) => result.provider_session_store_capture = capture,
            Err(error) => warn!(
                provider = %req.provider,
                run_id = %req.run_id,
                stage_id = %req.stage_id,
                error = %error,
                "Failed to stage reused ACP provider session store for settlement"
            ),
        }
        self.record_xcode_prompt_observations(&req, &result).await;
        Ok(result)
    }

    /// Close and remove a live ACP session.
    pub async fn close_session(&self, session_generation_id: &str) -> Result<()> {
        let session = self
            .live_sessions
            .lock()
            .await
            .remove(session_generation_id);
        let lease_cleanup = self
            .live_xcode_leases
            .lock()
            .await
            .remove(session_generation_id);
        let Some(session) = session else {
            self.release_xcode_leases(lease_cleanup).await;
            bail!("No live ACP session registered for generation id '{session_generation_id}'");
        };
        let close_result = session.close().await;
        self.release_xcode_leases(lease_cleanup).await;
        close_result
    }

    /// Remove a live session and signal its prompt to stop without waiting for
    /// the prompt-held session lock. Host-interruption recovery must use this
    /// path so it can durably schedule the replacement after wake.
    pub async fn request_close_session(&self, session_generation_id: &str) -> Result<()> {
        let session = self
            .live_sessions
            .lock()
            .await
            .remove(session_generation_id);
        let lease_cleanup = self
            .live_xcode_leases
            .lock()
            .await
            .remove(session_generation_id);
        let Some(session) = session else {
            self.release_xcode_leases(lease_cleanup).await;
            bail!("No live ACP session registered for generation id '{session_generation_id}'");
        };
        session.request_close();
        self.release_xcode_leases(lease_cleanup).await;
        Ok(())
    }

    /// Close and remove all live ACP sessions.
    pub async fn close_all_sessions(&self) -> usize {
        let sessions = {
            let mut live_sessions = self.live_sessions.lock().await;
            std::mem::take(&mut *live_sessions)
        };
        let lease_cleanups = {
            let mut live_xcode_leases = self.live_xcode_leases.lock().await;
            std::mem::take(&mut *live_xcode_leases)
        };
        for cleanup in lease_cleanups.into_values() {
            self.release_xcode_leases(Some(cleanup)).await;
        }
        let mut closed = 0;
        for (generation_id, session) in sessions {
            match session.close().await {
                Ok(_) => {
                    closed += 1;
                }
                Err(error) => warn!(
                    session_generation_id = %generation_id,
                    "ACP live session close during shutdown failed: {error}"
                ),
            }
        }
        closed
    }

    /// Route an execution request to the matching adapter or live session.
    pub async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        self.execute_inner(req, None).await
    }

    /// Persist the exact new process binding before the provider receives input.
    pub async fn execute_with_launch_observer(
        &self,
        req: ExecutionRequest,
        observer: Arc<dyn AcpLaunchObserver>,
    ) -> Result<ExecutionResult> {
        if req.reuse_existing_session {
            bail!("provider_process_launch_unobservable: fresh session required");
        }
        self.execute_inner(req, Some(observer)).await
    }

    pub async fn supports_p114_enforced_permissions(&self, provider: &str) -> bool {
        self.adapter_for(&canonical_acp_provider(provider))
            .await
            .is_ok_and(|adapter| {
                adapter.is_in_process_fixture()
                    || adapter
                        .bounded_ollama_text()
                        .is_some_and(AcpAdapter::p114_enforces_permissions)
            })
    }

    async fn execute_inner(
        &self,
        mut req: ExecutionRequest,
        launch_observer: Option<Arc<dyn AcpLaunchObserver>>,
    ) -> Result<ExecutionResult> {
        ensure_request_xcode_admission_enabled(&req)?;
        req.execution_root()?;
        crate::input_context::bind_request_manifest(&mut req)?;
        req.provider = canonical_acp_provider(&req.provider);
        let runtime = self.headless_xcode_runtime();
        let needs_headless = !req.brokered_xcode_intents().is_empty()
            || req.xcode_shim_injection_signal
            || req.requires_xcode_host_execution;
        // This scope ends on success, error, or future cancellation; live sessions
        // may remain reusable, but their invocation authority must not remain active.
        let _active_prompt = match runtime.as_ref().filter(|_| needs_headless) {
            Some(runtime) => Some(runtime.begin_prompt(&req)?),
            None => None,
        };
        let result = if req.reuse_existing_session {
            let session_generation_id = req.session_generation_id.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "reuse_existing_session was requested but no session_generation_id was provided"
                )
            })?;
            self.prompt_session(&session_generation_id, req.clone())
                .await
        } else {
            self.start_session_with_launch_observer(req.clone(), launch_observer).await
        };

        if let Err(error) = &result {
            self.record_xcode_broker_failure_observation(&req, error)
                .await;
        }

        result
    }

    async fn record_xcode_broker_failure_observation(
        &self,
        req: &ExecutionRequest,
        error: &anyhow::Error,
    ) {
        let Some(agent_execution_id) = req.agent_execution_id else {
            return;
        };
        let Some(intent) = req.brokered_xcode_intents().into_iter().next() else {
            return;
        };

        let update = XcodeRuntimeObservationUpdate::McpBrokerObservation(McpBrokerObservation {
            source: "xcode_mcp_broker".to_string(),
            backend_start_disposition: "failed_closed_before_session_new".to_string(),
            pool_id: None,
            lease_id: None,
            xcode_pid: None,
            backend_process_id: None,
            http_endpoint: None,
            xcode_home_disposition: None,
            xcode_tmpdir_disposition: None,
            simulator_selection: None,
            sibling_leases_at_spawn: None,
            backend_initialize_wait_ms: None,
            backend_startup_latency_ms: None,
            http_session_startup_latency_ms: None,
            backend_failure_class: Some(xcode_failure_class_from_error(error)),
            originating_execution_id: Some(agent_execution_id.to_string()),
            prompt_cycle_index: None,
            status_update: Some(format!(
                "Brokered Xcode MCP intent '{}' failed before session/new: {}",
                intent.runtime_id, error
            )),
        });

        let sink = self
            .xcode_runtime_observation_sink
            .read()
            .expect("xcode runtime observation sink lock poisoned")
            .clone();
        if let Err(sink_error) = sink
            .append_xcode_runtime_observation(agent_execution_id, update)
            .await
        {
            warn!(
                agent_execution_id = %agent_execution_id,
                error = %sink_error,
                "Failed to persist Xcode runtime observation"
            );
        }
    }

    async fn record_xcode_prompt_observations(
        &self,
        req: &ExecutionRequest,
        result: &ExecutionResult,
    ) {
        if result.xcode_shim_warning_events.is_empty() {
            return;
        }
        let Some(agent_execution_id) = req.agent_execution_id else {
            return;
        };
        let sink = self
            .xcode_runtime_observation_sink
            .read()
            .expect("xcode runtime observation sink lock poisoned")
            .clone();
        for warning in &result.xcode_shim_warning_events {
            let update = XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::Warning(
                warning.clone(),
            ));
            if let Err(sink_error) = sink
                .append_xcode_runtime_observation(agent_execution_id, update)
                .await
            {
                warn!(
                    agent_execution_id = %agent_execution_id,
                    error = %sink_error,
                    "Failed to persist Xcode residual path warning"
                );
            }
        }
    }

    /// Register an additional adapter (useful for testing or future dynamic registration).
    pub fn register(&mut self, adapter: Arc<dyn AcpAdapter>) {
        self.adapters
            .insert(adapter.provider_name().to_string(), adapter);
    }

    /// Create a manager pre-loaded with the given adapters.
    /// Useful for injecting fixture adapters in integration tests.
    pub fn new_with_adapters(adapters: Vec<Arc<dyn AcpAdapter>>) -> Self {
        let adapters: HashMap<String, Arc<dyn AcpAdapter>> = adapters
            .into_iter()
            .map(|a| (a.provider_name().to_string(), a))
            .collect();
        Self {
            adapters,
            live_sessions: Mutex::new(HashMap::new()),
            live_xcode_leases: Mutex::new(HashMap::new()),
            provider_capability_cache: ProviderCapabilityCache::default(),
            prompt_progress_sink: RwLock::new(Arc::new(NoopAcpPromptProgressSink)),
            provider_launch_gate: RwLock::new(Arc::new(NoopAcpProviderLaunchGate)),
            xcode_runtime_observation_sink: RwLock::new(Arc::new(NoopXcodeRuntimeObservationSink)),
            xcode_broker_lease_attacher: RwLock::new(Arc::new(NoopXcodeBrokerLeaseAttacher)),
            xcode_shim_runtime: RwLock::new(None),
            headless_xcode_runtime: RwLock::new(None),
        }
    }
}

fn ensure_xcode_admission_enabled() -> Result<()> {
    if env_flag_enabled("CHAINWORKS_XCODE_BROKER_DISABLED") {
        bail!("xcode_mcp_broker_disabled: headless Xcode admission is disabled");
    }
    Ok(())
}

fn ensure_request_xcode_admission_enabled(req: &ExecutionRequest) -> Result<()> {
    if req.xcode_shim_injection_signal
        || req.requires_xcode_host_execution
        || !req.brokered_xcode_intents().is_empty()
    {
        ensure_xcode_admission_enabled()?;
    }
    Ok(())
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

struct OpenedAcpSession {
    session: AcpSessionHandle,
    session_req: ExecutionRequest,
    lease_cleanup: Option<BrokeredXcodeLeaseCleanup>,
}

fn xcode_failure_class_from_error(error: &anyhow::Error) -> XcodeRuntimeFailureClass {
    let message = error.to_string();
    if message.contains("provider_http_mcp_unsupported") {
        XcodeRuntimeFailureClass::ProviderHttpMcpUnsupported
    } else if message.contains("xcode_mcp_registry_stale_stdio") {
        XcodeRuntimeFailureClass::XcodeMcpRegistryStaleStdio
    } else if message.contains("xcode_mcp_registry_ambiguous") {
        XcodeRuntimeFailureClass::XcodeMcpRegistryAmbiguous
    } else if message.contains("xcode_mcp_capacity_exhausted") {
        XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted
    } else if message.contains("xcode_mcp_initialize_timeout") {
        XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout
    } else if message.contains("xcode_mcp_action_required") {
        XcodeRuntimeFailureClass::XcodeMcpActionRequired
    } else if message.contains("xcode_mcp_first_connect_timeout") {
        XcodeRuntimeFailureClass::XcodeMcpFirstConnectTimeout
    } else if message.contains("pool_pid_drift") {
        XcodeRuntimeFailureClass::PoolPidDrift
    } else if message.contains("xcode_target_not_found") {
        XcodeRuntimeFailureClass::XcodeTargetNotFound
    } else if message.contains("xcode_target_ambiguous") {
        XcodeRuntimeFailureClass::XcodeTargetAmbiguous
    } else if message.contains("host_env_unavailable") {
        XcodeRuntimeFailureClass::HostEnvUnavailable
    } else {
        XcodeRuntimeFailureClass::BrokerInfrastructure
    }
}

impl Default for AcpRuntimeManager {
    fn default() -> Self {
        Self::new()
    }
}

fn should_keep_session_alive_after_prompt(requested: bool, status: &AgentStatus) -> bool {
    requested && matches!(status, AgentStatus::Completed | AgentStatus::Failed)
}

fn archive_context_for_runtime_manager_request(
    req: &ExecutionRequest,
    session_generation_id: Option<&str>,
    provider_session_id: Option<String>,
    failure_kind: &str,
) -> ProviderSessionStoreArchiveContext {
    ProviderSessionStoreArchiveContext {
        provider: req.provider.clone(),
        run_id: req.run_id.to_string(),
        stage_id: req.stage_id.clone(),
        agent_id: req.agent_id.clone(),
        agent_execution_id: req.agent_execution_id.as_ref().map(ToString::to_string),
        session_generation_id: session_generation_id
            .map(ToString::to_string)
            .or_else(|| req.session_generation_id.clone()),
        provider_session_id: provider_session_id.or_else(|| req.provider_session_id.clone()),
        failure_kind: failure_kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard};
    use domain::discovery::LegacyBroadDiscoveryPolicy;
    use domain::ids::AgentExecutionId;
    use tokio::sync::Mutex as TokioMutex;

    static XCODE_BROKER_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct DisabledXcodeEnv(Option<std::ffi::OsString>);

    impl DisabledXcodeEnv {
        fn set() -> Self {
            let previous = std::env::var_os("CHAINWORKS_XCODE_BROKER_DISABLED");
            std::env::set_var("CHAINWORKS_XCODE_BROKER_DISABLED", "1");
            Self(previous)
        }
    }

    impl Drop for DisabledXcodeEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("CHAINWORKS_XCODE_BROKER_DISABLED", value),
                None => std::env::remove_var("CHAINWORKS_XCODE_BROKER_DISABLED"),
            }
        }
    }

    struct FixtureObservationSink;

    #[async_trait::async_trait]
    impl XcodeRuntimeObservationSink for FixtureObservationSink {
        async fn append_xcode_runtime_observation(
            &self,
            _agent_execution_id: AgentExecutionId,
            _update: XcodeRuntimeObservationUpdate,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingObservationSink {
        updates: TokioMutex<Vec<(AgentExecutionId, XcodeRuntimeObservationUpdate)>>,
    }

    #[async_trait::async_trait]
    impl XcodeRuntimeObservationSink for RecordingObservationSink {
        async fn append_xcode_runtime_observation(
            &self,
            agent_execution_id: AgentExecutionId,
            update: XcodeRuntimeObservationUpdate,
        ) -> anyhow::Result<()> {
            self.updates.lock().await.push((agent_execution_id, update));
            Ok(())
        }
    }

    #[derive(Default)]
    struct NoopGrantStore;

    impl XcodeShimGrantStore for NoopGrantStore {
        fn insert_xcode_shim_grant(&self, _record: crate::XcodeShimGrantRecord) {}

        fn set_xcode_shim_grant_active_prompt(
            &self,
            _token_id: &str,
            _active_prompt: bool,
        ) -> bool {
            false
        }

        fn remove_xcode_shim_grant(&self, _token_id: &str) -> Option<crate::XcodeShimGrantRecord> {
            None
        }
    }

    #[derive(Default)]
    struct InvocationBindingStore {
        bindings: std::sync::Mutex<Vec<(String, AgentExecutionId)>>,
    }

    impl XcodeShimGrantStore for InvocationBindingStore {
        fn bind_xcode_shim_invocation(&self, token_id: &str, invocation_id: AgentExecutionId) {
            self.bindings
                .lock()
                .unwrap()
                .push((token_id.to_owned(), invocation_id));
        }

        fn insert_xcode_shim_grant(&self, _record: crate::XcodeShimGrantRecord) {}

        fn set_xcode_shim_grant_active_prompt(
            &self,
            _token_id: &str,
            _active_prompt: bool,
        ) -> bool {
            false
        }

        fn remove_xcode_shim_grant(&self, _token_id: &str) -> Option<crate::XcodeShimGrantRecord> {
            None
        }
    }

    #[tokio::test]
    async fn headless_shim_binds_invocation_before_exposing_launch_runtime() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().unwrap();
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let store = Arc::new(InvocationBindingStore::default());
        manager.set_xcode_shim_runtime(
            store.clone(),
            "/tmp/fixture-shim.sock",
            "/tmp/fixture-shims",
        );
        let mut req = request_with_go_toolchain_scope();
        req.agent_execution_id = Some(AgentExecutionId::new());
        req.requires_xcode_host_execution = true;
        let mut launch_spec = AcpLaunchSpec::new("fixture-not-launched");
        manager
            .attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec)
            .await
            .unwrap();
        let runtime = launch_spec.xcode_shim_runtime.unwrap();
        assert_eq!(
            store.bindings.lock().unwrap().as_slice(),
            &[(runtime.token_id, req.agent_execution_id.unwrap())]
        );
    }

    #[tokio::test]
    async fn headless_shim_reuse_is_rejected_before_live_session_lookup() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        for (injection, host_execution) in [(true, false), (false, true)] {
            let mut req = request_with_go_toolchain_scope();
            req.xcode_shim_injection_signal = injection;
            req.requires_xcode_host_execution = host_execution;
            let error = manager.prompt_session("not-live", req).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "headless_shim_reuse_requires_fresh_session"
            );
        }
    }

    struct ActiveProbeAdapter {
        runtime: Arc<HeadlessRuntime>,
        calls: std::sync::atomic::AtomicUsize,
        entered: tokio::sync::Notify,
        wait: bool,
    }

    async fn disabled_preparation_result(invalid_selector: bool) -> (bool, Option<String>, usize) {
        let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        manager.set_headless_xcode_runtime(fixture.runtime.clone());
        let req = fixture.request();
        let mut input = fixture.input(&req);
        if invalid_selector {
            input.project_selector = Some("missing-project.xcodeproj".into());
        }
        let result = {
            let _lock = XCODE_BROKER_ENV_LOCK.lock().unwrap();
            let _disabled = DisabledXcodeEnv::set();
            manager
                .prepare_headless_xcode(input, fixture.journal.clone())
                .await
                .err()
                .map(|error| error.to_string())
        };
        (
            manager.headless_xcode_enabled(),
            result,
            fixture.host.opens.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn headless_kill_switch_rejects_before_project_resolution() {
        let (enabled, error, opens) = disabled_preparation_result(true).await;
        assert!(
            enabled,
            "disabled production must not become fixture fallback"
        );
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.starts_with("xcode_mcp_broker_disabled:")),
            "unexpected result: {error:?}"
        );
        assert_eq!(opens, 0);
    }

    #[tokio::test]
    async fn headless_kill_switch_performs_no_preparation_effects() {
        let (enabled, error, opens) = disabled_preparation_result(false).await;
        assert!(
            enabled,
            "disabled production must not become fixture fallback"
        );
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.starts_with("xcode_mcp_broker_disabled:")),
            "unexpected result: {error:?}"
        );
        assert_eq!(opens, 0);
    }

    #[tokio::test]
    async fn headless_kill_switch_denies_launch_paths_and_shim_attachment() {
        for configured in [false, true] {
            for (injection, host_execution) in [(true, false), (false, true)] {
                let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
                let adapter = Arc::new(ActiveProbeAdapter {
                    runtime: fixture.runtime.clone(),
                    calls: 0.into(),
                    entered: tokio::sync::Notify::new(),
                    wait: false,
                });
                let manager = AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]);
                if configured {
                    manager.set_headless_xcode_runtime(fixture.runtime.clone());
                }
                let store = Arc::new(InvocationBindingStore::default());
                manager.set_xcode_shim_runtime(
                    store.clone(),
                    "/tmp/fixture-shim.sock",
                    "/tmp/fixture-shims",
                );
                let mut req = fixture.request();
                req.mcp_servers.clear();
                req.xcode_shim_injection_signal = injection;
                req.requires_xcode_host_execution = host_execution;
                let mut spec = AcpLaunchSpec::new("fixture-never-launched");
                let errors = {
                    let _lock = XCODE_BROKER_ENV_LOCK.lock().unwrap();
                    let _disabled = DisabledXcodeEnv::set();
                    [
                        manager.execute(req.clone()).await.map(|_| ()),
                        manager.start_session(req.clone()).await.map(|_| ()),
                        manager
                            .prompt_session("not-live", req.clone())
                            .await
                            .map(|_| ()),
                        manager
                            .attach_provider_session_for_resurrection(req.clone())
                            .await
                            .map(|_| ()),
                        manager
                            .attach_xcode_shim_runtime_if_needed(&req, &mut spec)
                            .await,
                    ]
                    .map(|result| result.err().map(|error| error.to_string()))
                };
                for error in errors {
                    assert!(
                        error
                            .as_deref()
                            .is_some_and(|error| error.starts_with("xcode_mcp_broker_disabled:")),
                        "configured={configured}, injection={injection}: {error:?}"
                    );
                }
                assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
                assert!(spec.xcode_shim_runtime.is_none());
                assert!(store.bindings.lock().unwrap().is_empty());
            }
        }
    }

    #[async_trait::async_trait]
    impl AcpAdapter for ActiveProbeAdapter {
        fn provider_name(&self) -> &str {
            "fixture"
        }
        async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.runtime
                .forward(
                    req.agent_execution_id.unwrap(),
                    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
                )
                .await?;
            self.entered.notify_one();
            if self.wait {
                std::future::pending::<()>().await;
            }
            bail!("fixture_prompt_finished")
        }
    }

    #[tokio::test]
    async fn headless_execute_checks_commit_before_adapter_execution() {
        let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
        let adapter = Arc::new(ActiveProbeAdapter {
            runtime: fixture.runtime.clone(),
            calls: 0.into(),
            entered: tokio::sync::Notify::new(),
            wait: false,
        });
        let manager = AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]);
        manager.set_headless_xcode_runtime(fixture.runtime.clone());
        let mut req = fixture.request();
        req.mcp_servers.clear();
        req.requires_xcode_host_execution = true;
        assert!(manager.execute(req).await.is_err());
        assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn headless_execute_keeps_active_guard_until_error_or_cancellation() {
        for wait in [false, true] {
            let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
            let adapter = Arc::new(ActiveProbeAdapter {
                runtime: fixture.runtime.clone(),
                calls: 0.into(),
                entered: tokio::sync::Notify::new(),
                wait,
            });
            let manager = AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]);
            manager.set_headless_xcode_runtime(fixture.runtime.clone());
            let mut req = fixture.request();
            req.mcp_servers.clear();
            req.requires_xcode_host_execution = true;
            let prepared = manager
                .prepare_headless_xcode(fixture.input(&req), fixture.journal.clone())
                .await
                .unwrap();
            manager.commit_headless_xcode(&prepared, &req).unwrap();
            if wait {
                let mut execute = Box::pin(manager.execute(req.clone()));
                tokio::select! {
                    _ = adapter.entered.notified() => {},
                    result = &mut execute => panic!("prompt stopped before cancellation: {result:?}"),
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => panic!("fixture prompt did not start"),
                }
                drop(execute);
            } else {
                assert_eq!(
                    manager.execute(req.clone()).await.unwrap_err().to_string(),
                    "fixture_prompt_finished"
                );
            }
            assert_eq!(adapter.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert!(fixture
                .runtime
                .forward(
                    req.agent_execution_id.unwrap(),
                    serde_json::json!({"jsonrpc":"2.0","id":2,"method":"ping"})
                )
                .await
                .is_err());
            assert!(fixture.runtime.validate_committed(&req).is_err());
            drop(prepared);
        }
    }

    #[test]
    fn returns_configured_xcode_runtime_observation_sink() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let sink: Arc<dyn XcodeRuntimeObservationSink> = Arc::new(FixtureObservationSink);

        manager.set_xcode_runtime_observation_sink(sink.clone());

        assert!(Arc::ptr_eq(
            &sink,
            &manager.xcode_runtime_observation_sink()
        ));
    }

    #[test]
    fn keep_alive_request_preserves_failed_prompt_for_output_repair() {
        assert!(
            should_keep_session_alive_after_prompt(true, &AgentStatus::Failed),
            "a failed prompt may still have a live session that executor can repair in-place"
        );
        assert!(should_keep_session_alive_after_prompt(
            true,
            &AgentStatus::Completed
        ));
        assert!(!should_keep_session_alive_after_prompt(
            false,
            &AgentStatus::Failed
        ));
    }

    #[test]
    fn provider_session_id_ref_is_stable_and_redacted() {
        let raw = "claude-provider-session-secret-123";
        let first = provider_session_id_ref(raw);
        let second = provider_session_id_ref(raw);

        assert_eq!(first, second);
        assert!(first.starts_with("sha256:"));
        assert_eq!(first.len(), "sha256:".len() + 64);
        assert!(
            !first.contains(raw),
            "provider session refs must not expose the raw continuation handle"
        );
    }

    #[test]
    fn provider_session_identity_mismatch_message_omits_raw_handles() {
        let expected = "claude-expected-session-secret";
        let actual = "claude-actual-session-secret";
        let message = provider_session_identity_mismatch_message(
            "provider_session_resurrection_identity_mismatch",
            expected,
            actual,
        );

        assert!(message.contains("provider_session_resurrection_identity_mismatch"));
        assert!(message.contains("expected_ref 'sha256:"));
        assert!(message.contains("actual_ref 'sha256:"));
        assert!(
            !message.contains(expected) && !message.contains(actual),
            "mismatch diagnostics must not leak raw provider session ids: {message}"
        );
    }

    struct RecordingLeaseAttacher {
        released: Arc<TokioMutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl XcodeBrokerLeaseAttacher for RecordingLeaseAttacher {
        async fn attach_brokered_xcode_leases(
            &self,
            req: &ExecutionRequest,
        ) -> anyhow::Result<BrokeredXcodeLeaseAttachment> {
            Ok(BrokeredXcodeLeaseAttachment::new(req.clone()))
        }

        async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> anyhow::Result<()> {
            self.released.lock().await.extend_from_slice(lease_ids);
            Ok(())
        }
    }

    struct SpawnMarkerAdapter {
        script_path: String,
    }

    #[async_trait::async_trait]
    impl AcpAdapter for SpawnMarkerAdapter {
        fn provider_name(&self) -> &str {
            "fixture"
        }

        fn prepare_launch_spec(
            &self,
            _req: &ExecutionRequest,
            _resources: &mut LaunchResourceGuard,
        ) -> Result<AcpLaunchSpec> {
            Ok(AcpLaunchSpec::new(&self.script_path))
        }

        fn prepare_session_new_spec(&self, _req: &ExecutionRequest) -> Result<AcpSessionNewSpec> {
            Ok(AcpSessionNewSpec::new("fixture-model", "default"))
        }
    }

    fn request_with_go_toolchain_scope() -> ExecutionRequest {
        ExecutionRequest {
            run_id: domain::ids::RunId::new(),
            stage_id: "stage_go".to_string(),
            attempt_number: 1,
            agent_id: "agent_go".to_string(),
            provider: "fixture".to_string(),
            workspace_root: "/tmp/workspace".to_string(),
            prompt: "prompt".to_string(),
            session_generation_id: Some("generation-go".to_string()),
            legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
            owner_kind: "stage_execution".to_string(),
            toolchain_home: Some("/tmp/toolchain-home".to_string()),
            toolchain_go_scope_enabled: true,

            ..crate::test_requests::execution_request()
        }
    }

    #[tokio::test]
    async fn required_worktree_fails_before_new_reuse_or_resurrection() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let mut req = request_with_go_toolchain_scope();
        req.worktree_strategy = Some("shared_implementation_worktree".into());
        for result in [
            manager.start_session(req.clone()).await.map(|_| ()),
            manager
                .prompt_session("nonexistent", req.clone())
                .await
                .map(|_| ()),
            manager
                .attach_provider_session_for_resurrection(req)
                .await
                .map(|_| ()),
        ] {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("missing_required_worktree"));
        }
    }

    #[cfg(unix)]
    fn spawn_marker_script(tmp: &tempfile::TempDir, marker: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;

        let script = tmp.path().join("spawn_marker.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        script.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn go_toolchain_scope_enabled_without_toolchain_home_fails_before_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("spawned.txt");
        let adapter = Arc::new(SpawnMarkerAdapter {
            script_path: spawn_marker_script(&tmp, &marker),
        });
        let manager = AcpRuntimeManager::new_with_adapters(vec![adapter]);
        let mut req = request_with_go_toolchain_scope();
        req.toolchain_home = None;

        let err = manager
            .start_session(req)
            .await
            .expect_err("missing toolchain_home must fail closed");

        assert!(
            err.to_string()
                .contains("toolchain_mapping_setup_failed for Go session scope"),
            "error should identify Go toolchain mapping failure: {err}"
        );
        assert!(
            !marker.exists(),
            "manager must fail before spawning provider subprocess"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn go_toolchain_scope_enabled_without_session_generation_id_fails_before_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("spawned.txt");
        let adapter = Arc::new(SpawnMarkerAdapter {
            script_path: spawn_marker_script(&tmp, &marker),
        });
        let manager = AcpRuntimeManager::new_with_adapters(vec![adapter]);
        let mut req = request_with_go_toolchain_scope();
        req.toolchain_home = Some(tmp.path().join("toolchains").to_string_lossy().into_owned());
        req.session_generation_id = None;

        let err = manager
            .start_session(req)
            .await
            .expect_err("missing session_generation_id must fail closed");

        assert!(
            err.to_string()
                .contains("toolchain_mapping_setup_failed for Go session scope"),
            "error should identify Go toolchain mapping failure: {err}"
        );
        assert!(
            !marker.exists(),
            "manager must fail before spawning provider subprocess"
        );
    }

    #[tokio::test]
    async fn close_session_releases_orphaned_xcode_lease_cleanup_when_live_session_is_missing() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let released = Arc::new(TokioMutex::new(Vec::new()));
        let attacher = Arc::new(RecordingLeaseAttacher {
            released: Arc::clone(&released),
        });
        manager.live_xcode_leases.lock().await.insert(
            "generation-orphaned".to_string(),
            BrokeredXcodeLeaseCleanup {
                attacher,
                lease_ids: vec!["lease-orphaned".to_string()],
            },
        );

        let result = manager.close_session("generation-orphaned").await;

        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("No live ACP session")),
            "close_session should still report the missing live session"
        );
        assert_eq!(released.lock().await.as_slice(), ["lease-orphaned"]);
        assert!(manager
            .live_xcode_leases
            .lock()
            .await
            .get("generation-orphaned")
            .is_none());
    }

    #[tokio::test]
    async fn broker_disabled_env_rejects_required_xcode_shim_injection() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().expect("env lock poisoned");
        let disabled = DisabledXcodeEnv::set();

        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let mut launch_spec = crate::adapters::AcpLaunchSpec::new("/bin/sh");
        let req = ExecutionRequest {
            run_id: domain::ids::RunId::new(),
            stage_id: "stage_xcode".to_string(),
            attempt_number: 1,
            agent_id: "agent_xcode".to_string(),
            provider: "claude".to_string(),
            workspace_root: "/tmp/workspace".to_string(),
            prompt: "prompt".to_string(),
            legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
            xcode_shim_injection_signal: true,
            requires_xcode_host_execution: true,
            owner_kind: "stage_execution".to_string(),

            ..crate::test_requests::execution_request()
        };

        let result = manager
            .attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec)
            .await;
        drop(disabled);
        drop(_guard);

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("xcode_mcp_broker_disabled:"));
        assert!(launch_spec.xcode_shim_runtime.is_none());
        assert!(launch_spec
            .env
            .iter()
            .all(|(name, _)| !name.starts_with("CHAINWORKS_XCODE_SHIM_")));
    }

    #[tokio::test]
    async fn xcode_shim_runtime_attachment_is_persisted_as_observation() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().expect("env lock poisoned");
        let previous = std::env::var("CHAINWORKS_XCODE_BROKER_DISABLED").ok();
        std::env::remove_var("CHAINWORKS_XCODE_BROKER_DISABLED");

        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let sink = Arc::new(RecordingObservationSink::default());
        manager.set_xcode_runtime_observation_sink(sink.clone());
        manager.set_xcode_shim_runtime(
            Arc::new(NoopGrantStore),
            "/tmp/chainworks-test-xcode-shim.sock",
            "/tmp/chainworks-test-xcode-shims",
        );

        let agent_execution_id = AgentExecutionId::new();
        let mut req = ExecutionRequest {
            agent_execution_id: Some(agent_execution_id),
            run_id: domain::ids::RunId::new(),
            stage_id: "stage_xcode".to_string(),
            attempt_number: 1,
            agent_id: "agent_xcode".to_string(),
            provider: "junie".to_string(),
            workspace_root: "/tmp/workspace".to_string(),
            prompt: "prompt".to_string(),
            legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
            requires_xcode_host_execution: true,
            owner_kind: "stage_execution".to_string(),

            ..crate::test_requests::execution_request()
        };
        req.worktree_root = Some("/tmp/read-only-worktree".into());
        req.worktree_strategy = Some("shared_implementation_worktree".into());
        let mut launch_spec = crate::adapters::AcpLaunchSpec::new("/bin/sh");

        manager
            .attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec)
            .await
            .expect("xcode shim attach");

        assert!(
            launch_spec.xcode_shim_runtime.is_some(),
            "requires_xcode_host_execution must inject shim runtime"
        );
        let updates = sink.updates.lock().await;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, agent_execution_id);
        match &updates[0].1 {
            XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::ShimRuntimeAttached(
                event,
            )) => {
                assert_eq!(event.source, "xcode_shim_runtime");
                assert_eq!(event.reason, "requires_xcode_host_execution");
                assert_eq!(event.workspace_root, "/tmp/read-only-worktree");
                assert_eq!(
                    launch_spec
                        .xcode_shim_runtime
                        .as_ref()
                        .unwrap()
                        .workspace_root,
                    "/tmp/read-only-worktree"
                );
                assert_eq!(
                    event.lease_id,
                    launch_spec.xcode_shim_runtime.as_ref().unwrap().lease_id
                );
                assert_eq!(
                    event.agent_execution_id.as_deref(),
                    Some(agent_execution_id.to_string().as_str())
                );
            }
            other => panic!("unexpected xcode observation update: {other:?}"),
        }
        match previous {
            Some(value) => std::env::set_var("CHAINWORKS_XCODE_BROKER_DISABLED", value),
            None => std::env::remove_var("CHAINWORKS_XCODE_BROKER_DISABLED"),
        }
    }

    #[test]
    fn only_supported_provider_aliases_resolve_to_live_adapters() {
        let manager = AcpRuntimeManager::new();

        assert!(manager.get_adapter("claude_acp").is_some());
        assert!(manager.get_adapter("codex_acp").is_some());
        assert!(manager.get_adapter("antigravity_acp").is_some());
        for retired_alias in ["gemini", "gemini_acp", "gemini_cli", "gemini_cli_acp"] {
            assert!(
                manager.get_adapter(retired_alias).is_none(),
                "{retired_alias}"
            );
        }
        assert!(manager.get_adapter("auggie_acp").is_none());
        assert!(manager.get_adapter("junie_acp").is_none());
    }

    struct AdmissionProbeAdapter {
        provider: &'static str,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl AcpAdapter for AdmissionProbeAdapter {
        fn provider_name(&self) -> &str {
            self.provider
        }

        async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ExecutionResult::new(
                req.agent_execution_id.unwrap(),
                AgentStatus::Completed,
            ))
        }
    }

    #[tokio::test]
    async fn retired_providers_cannot_start_even_when_adapters_are_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let mut accepted = Vec::new();
        for (alias, canonical) in [
            ("junie", "junie"),
            ("junie_acp", "junie"),
            ("auggie", "auggie"),
            ("auggie_acp", "auggie"),
        ] {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut manager = AcpRuntimeManager::new_with_adapters(Vec::new());
            manager.register(Arc::new(AdmissionProbeAdapter {
                provider: canonical,
                calls: calls.clone(),
            }));
            let req = ExecutionRequest {
                agent_execution_id: Some(AgentExecutionId::new()),
                provider: alias.into(),
                workspace_root: tmp.path().to_string_lossy().into_owned(),
                ..crate::test_requests::execution_request()
            };
            match manager.start_session(req).await {
                Ok(_) => accepted.push(alias),
                Err(error) => assert_eq!(
                    error.to_string(),
                    format!("No adapter registered for provider '{canonical}'")
                ),
            }
            if calls.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                accepted.push(canonical);
            }
        }
        assert!(
            accepted.is_empty(),
            "retired providers reached registered adapters: {accepted:?}"
        );
    }

    #[tokio::test]
    async fn active_and_unknown_fixture_adapters_still_execute() {
        let tmp = tempfile::tempdir().unwrap();
        for (alias, canonical) in [
            ("claude_acp", "claude"),
            ("codex_acp", "codex"),
            ("antigravity_acp", "antigravity"),
            ("fixture-custom", "fixture-custom"),
        ] {
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let manager =
                AcpRuntimeManager::new_with_adapters(vec![Arc::new(AdmissionProbeAdapter {
                    provider: canonical,
                    calls: calls.clone(),
                })]);
            let execution_id = AgentExecutionId::new();
            let result = manager
                .execute(ExecutionRequest {
                    agent_execution_id: Some(execution_id),
                    provider: alias.into(),
                    workspace_root: tmp.path().to_string_lossy().into_owned(),
                    ..crate::test_requests::execution_request()
                })
                .await
                .unwrap();
            assert_eq!(result.agent_execution_id, execution_id);
            assert_eq!(result.status, AgentStatus::Completed);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    struct ReuseAdmissionLeaseAttacher(Arc<TokioMutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl XcodeBrokerLeaseAttacher for ReuseAdmissionLeaseAttacher {
        async fn attach_brokered_xcode_leases(
            &self,
            req: &ExecutionRequest,
        ) -> Result<BrokeredXcodeLeaseAttachment> {
            Ok(BrokeredXcodeLeaseAttachment::new(req.clone()))
        }

        async fn rebind_brokered_xcode_leases(
            &self,
            _lease_ids: &[String],
            req: &ExecutionRequest,
        ) -> Result<()> {
            self.0.lock().await.push(format!("rebind:{}", req.provider));
            Ok(())
        }

        async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> Result<()> {
            self.0.lock().await.extend_from_slice(lease_ids);
            Ok(())
        }
    }

    #[tokio::test]
    async fn retired_reuse_request_preserves_identity_errors_and_live_claude_session() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("prompts.txt");
        let script = tmp.path().join("reuse.py");
        std::fs::write(
            &script,
            [
                include_str!("../tests/fixtures/protocol.py"),
                r#"
initialize()
open_session("live-claude", "session/new")
while True:
    message = recv()
    if message is None or message.get("method") == "session/close":
        break
    if message.get("method") == "session/prompt":
        with open(sys.argv[1], "a") as marker:
            marker.write("prompt\n")
        finish_prompt(message, "live-claude")
"#,
            ]
            .concat(),
        )
        .unwrap();
        let req = ExecutionRequest {
            agent_execution_id: Some(AgentExecutionId::new()),
            provider: "claude".into(),
            workspace_root: tmp.path().to_string_lossy().into_owned(),
            session_generation_id: Some("retirement-generation".into()),
            keep_session_alive: true,
            ..crate::test_requests::execution_request()
        };
        let child = tokio::process::Command::new("python3")
            .arg("-u")
            .arg(&script)
            .arg(&marker)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let session = crate::session::AcpSession::start(child, &req, &Default::default())
            .await
            .unwrap();
        let manager = AcpRuntimeManager::new();
        manager.live_sessions.lock().await.insert(
            "retirement-generation".into(),
            AcpSessionHandle::new(session),
        );
        let lease_events = Arc::new(TokioMutex::new(Vec::new()));
        manager.live_xcode_leases.lock().await.insert(
            "retirement-generation".into(),
            BrokeredXcodeLeaseCleanup {
                attacher: Arc::new(ReuseAdmissionLeaseAttacher(lease_events.clone())),
                lease_ids: vec!["retirement-lease".into()],
            },
        );
        for (alias, canonical) in [("junie_acp", "junie"), ("auggie", "auggie")] {
            let retired = ExecutionRequest {
                provider: alias.into(),
                reuse_existing_session: true,
                ..req.clone()
            };
            let missing = manager
                .prompt_session("missing-generation", retired.clone())
                .await
                .unwrap_err();
            assert_eq!(
                missing.to_string(),
                "No live ACP session registered for generation id 'missing-generation'"
            );
            let mismatch = manager
                .prompt_session(
                    "retirement-generation",
                    ExecutionRequest {
                        provider_session_id: Some("wrong-provider-session".into()),
                        ..retired.clone()
                    },
                )
                .await
                .unwrap_err();
            assert!(mismatch
                .to_string()
                .starts_with("Live ACP session provider_session_id mismatch"));
            let missing_root = manager
                .prompt_session(
                    "retirement-generation",
                    ExecutionRequest {
                        worktree_strategy: Some("shared_implementation_worktree".into()),
                        ..retired.clone()
                    },
                )
                .await
                .unwrap_err();
            assert!(missing_root
                .to_string()
                .contains("missing_required_worktree"));
            let error = manager
                .execute(retired)
                .await
                .expect_err("retired provider must not reuse live Claude handle");
            assert_eq!(
                error.to_string(),
                format!("No adapter registered for provider '{canonical}'")
            );
            assert!(
                manager
                    .has_live_session("retirement-generation", Some("live-claude"))
                    .await
            );
            assert!(
                !marker.exists(),
                "retired request reached the provider prompt"
            );
            assert!(
                lease_events.lock().await.is_empty(),
                "retired request rebound or released a lease"
            );
        }
        let result = manager
            .execute(ExecutionRequest {
                reuse_existing_session: true,
                ..req
            })
            .await
            .unwrap();
        assert_eq!(result.status, AgentStatus::Completed);
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "prompt\n");
        assert_eq!(*lease_events.lock().await, ["rebind:claude"]);
        manager
            .close_session("retirement-generation")
            .await
            .unwrap();
    }
}
