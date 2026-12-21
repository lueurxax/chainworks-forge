use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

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
    pub(crate) generation_reservations: crate::source_confinement::GenerationReservations,
    pub(crate) source_installations: HashMap<String, crate::source_confinement::SourceProviderInstallation>,
    pub(crate) live_sessions: Mutex<HashMap<String, AcpSessionHandle>>,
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
    format!("sha256:{:x}", Sha256::digest(provider_session_id.as_bytes()))
}

fn provider_session_identity_mismatch_message(context: &str, expected: &str, actual: &str) -> String {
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

fn prepare_request_admission(req: &mut ExecutionRequest, canonicalize_provider: bool) -> Result<()> {
    ensure_request_xcode_admission_enabled(req)?;
    req.execution_root()?;
    crate::input_context::bind_request_manifest(req)?;
    if canonicalize_provider {
        req.provider = canonical_acp_provider(&req.provider);
    }
    Ok(())
}

fn read_rw<T: Clone>(lock: &RwLock<T>, label: &str) -> T {
    lock.read().unwrap_or_else(|_| panic!("{label} lock poisoned")).clone()
}

fn write_rw<T>(lock: &RwLock<T>, label: &str, value: T) {
    *lock.write().unwrap_or_else(|_| panic!("{label} lock poisoned")) = value;
}

impl AcpRuntimeManager {
    /// Create a manager with the supported live ACP and bounded local text adapters.
    pub fn new() -> Self {
        let manager = Self::new_with_adapters(vec![
            Arc::new(ClaudeAgentAdapter::new()),
            Arc::new(CodexAdapter::new()),
            Arc::new(AntigravityAdapter::new()),
            Arc::new(OllamaTextAdapter::default()),
        ]);
        info!(registered_providers = ?manager.adapters.keys().collect::<Vec<_>>(), "AcpRuntimeManager initialised");
        manager
    }

    pub fn get_adapter(&self, provider: &str) -> Option<Arc<dyn AcpAdapter>> {
        self.adapters.get(&canonical_acp_provider(provider)).cloned()
    }
    pub fn set_xcode_runtime_observation_sink(&self, sink: Arc<dyn XcodeRuntimeObservationSink>) {
        write_rw(&self.xcode_runtime_observation_sink, "xcode runtime observation sink", sink);
    }
    pub fn set_prompt_progress_sink(&self, sink: Arc<dyn AcpPromptProgressSink>) {
        write_rw(&self.prompt_progress_sink, "prompt progress sink", sink);
    }
    pub fn set_provider_launch_gate(&self, gate: Arc<dyn AcpProviderLaunchGate>) {
        write_rw(&self.provider_launch_gate, "provider launch gate", gate);
    }
    pub(crate) fn prompt_progress_sink(&self) -> Arc<dyn AcpPromptProgressSink> {
        read_rw(&self.prompt_progress_sink, "prompt progress sink")
    }
    fn provider_launch_gate(&self) -> Arc<dyn AcpProviderLaunchGate> {
        read_rw(&self.provider_launch_gate, "provider launch gate")
    }
    pub fn xcode_runtime_observation_sink(&self) -> Arc<dyn XcodeRuntimeObservationSink> {
        read_rw(&self.xcode_runtime_observation_sink, "xcode runtime observation sink")
    }
    pub fn set_xcode_broker_lease_attacher(&self, attacher: Arc<dyn XcodeBrokerLeaseAttacher>) {
        write_rw(&self.xcode_broker_lease_attacher, "xcode broker lease attacher", attacher);
    }
    pub fn set_headless_xcode_runtime(&self, runtime: Arc<HeadlessRuntime>) {
        write_rw(&self.headless_xcode_runtime, "headless runtime", Some(runtime));
    }
    pub fn headless_xcode_enabled(&self) -> bool { self.headless_xcode_runtime().is_some() }
    fn headless_xcode_runtime(&self) -> Option<Arc<HeadlessRuntime>> {
        read_rw(&self.headless_xcode_runtime, "headless runtime")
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
    pub fn commit_headless_xcode(&self, prepared: &PreparedXcodeInvocation, req: &ExecutionRequest) -> Result<()> {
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
        write_rw(
            &self.xcode_shim_runtime,
            "xcode shim runtime",
            Some(XcodeShimRuntimeConfig { store, socket_path: socket_path.into(), shim_dir: shim_dir.into() }),
        );
    }

    async fn adapter_for(&self, provider: &str) -> Result<Arc<dyn AcpAdapter>> {
        let provider = canonical_acp_provider(provider);
        reject_retired_provider(&provider)?;
        self.adapters
            .get(&provider)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("No adapter registered for provider '{provider}'"))
    }

    async fn register_live_session(
        &self,
        generation_id: String,
        session: AcpSessionHandle,
        lease_cleanup: Option<BrokeredXcodeLeaseCleanup>,
    ) {
        self.live_sessions.lock().await.insert(generation_id.clone(), session);
        if let Some(cleanup) = lease_cleanup {
            self.live_xcode_leases.lock().await.insert(generation_id, cleanup);
        }
    }

    async fn unregister_live_session(&self, generation_id: &str) -> Option<BrokeredXcodeLeaseCleanup> {
        self.live_sessions.lock().await.remove(generation_id);
        self.live_xcode_leases.lock().await.remove(generation_id)
    }

    async fn verify_opened_provider_session_id(
        &self,
        session: &AcpSessionHandle,
        lease_cleanup: &mut Option<BrokeredXcodeLeaseCleanup>,
        expected_id: &str,
        context: &str,
    ) -> Result<String> {
        let actual_id = session.provider_session_id().await;
        if actual_id != expected_id {
            let _ = session.close_with_behavior(AcpSessionCloseBehavior::Delete).await;
            self.release_xcode_leases(lease_cleanup.take()).await;
            bail!(
                "{}",
                provider_session_identity_mismatch_message(context, expected_id, &actual_id)
            );
        }
        Ok(actual_id)
    }

    async fn get_live_session(&self, generation_id: &str) -> Option<AcpSessionHandle> {
        let session = self.live_sessions.lock().await.get(generation_id).cloned()?;
        if session.is_live().await {
            return Some(session);
        }
        let cleanup = self.remove_observed_session(generation_id, &session).await;
        self.release_xcode_leases(cleanup).await;
        None
    }

    async fn live_session(&self, generation_id: &str) -> Result<AcpSessionHandle> {
        self.get_live_session(generation_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("No live ACP session registered for generation id '{generation_id}'"))
    }

    async fn remove_observed_session(
        &self,
        generation_id: &str,
        observed: &AcpSessionHandle,
    ) -> Option<BrokeredXcodeLeaseCleanup> {
        // A liveness query or failed prompt can resume after the generation
        // was closed and claimed again. Remove only the handle it examined.
        let mut sessions = self.live_sessions.lock().await;
        if !sessions.get(generation_id).is_some_and(|handle| handle.same_session(observed)) {
            return None;
        }
        let cleanup = self.live_xcode_leases.lock().await.remove(generation_id);
        sessions.remove(generation_id);
        cleanup
    }

    async fn remove_and_archive_failed_prompt(
        &self,
        session: &AcpSessionHandle,
        req: &ExecutionRequest,
        generation_id: Option<&str>,
        unregistered_cleanup: Option<BrokeredXcodeLeaseCleanup>,
    ) {
        let cleanup = match generation_id {
            Some(id) => self.remove_observed_session(id, session).await,
            None => unregistered_cleanup,
        };
        let provider_session_id = session.provider_session_id().await;
        let _ = session
            .close_with_behavior(AcpSessionCloseBehavior::ArchiveFailure(
                archive_context_for_runtime_manager_request(
                    req,
                    generation_id,
                    Some(provider_session_id),
                    "acp_prompt_error",
                ),
            ))
            .await;
        self.release_xcode_leases(cleanup).await;
    }

    async fn stage_session_store(
        &self,
        session: &AcpSessionHandle,
        req: &ExecutionRequest,
        generation_id: Option<&str>,
        result: &mut ExecutionResult,
        reused: bool,
    ) {
        let capture_context = archive_context_for_runtime_manager_request(
            req,
            generation_id,
            result.provider_session_id.clone(),
            "pending_settlement",
        );
        match session.stage_provider_session_store_for_outcome(&capture_context).await {
            Ok(capture) => result.provider_session_store_capture = capture,
            Err(error) => warn!(
                provider = %req.provider,
                run_id = %req.run_id,
                stage_id = %req.stage_id,
                error = %error,
                "{}",
                if reused {
                    "Failed to stage reused ACP provider session store for settlement"
                } else {
                    "Failed to stage ACP provider session store for settlement"
                }
            ),
        }
    }

    pub async fn has_live_session(
        &self,
        generation_id: &str,
        provider_session_id: Option<&str>,
    ) -> bool {
        let Some(session) = self.get_live_session(generation_id).await else {
            return false;
        };
        match provider_session_id {
            Some(expected) => session.provider_session_id().await == expected,
            None => true,
        }
    }

    pub async fn live_session_process_binding(
        &self,
        generation_id: &str,
    ) -> Option<AcpLiveSessionProcessBinding> {
        let session = self.get_live_session(generation_id).await?;
        let child_pid = session.child_pid().await?;
        Some(AcpLiveSessionProcessBinding {
            child_pid,
            // ACP adapters launch children into a fresh process group with child_pid as pgid.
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
        prepare_request_admission(&mut req, true)?;
        let _reservation = self.reserve_ordinary_startup(req.session_generation_id.as_deref()).await?;
        let provider = req.provider.clone();
        let adapter = self.adapter_for(&provider).await?;
        if let Some(model) = adapter.bounded_ollama_text() {
            let observer = launch_observer.as_deref().ok_or_else(|| {
                anyhow::anyhow!("provider_process_launch_unobservable: bounded model API requires an observer")
            })?;
            return model.execute_observed(req, observer).await;
        }
        info!(provider = %provider, run_id = %req.run_id, stage_id = %req.stage_id, "AcpRuntimeManager: starting session");

        let opened = match self
            .open_ordered_session_with_launch_observer(adapter.clone(), &req, launch_observer.clone())
            .await
        {
            Ok(opened) => opened,
            Err(err)
                if req.brokered_xcode_intents().is_empty()
                    && err.to_string().contains("does not provide process launch specs") =>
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
        let OpenedAcpSession { session, session_req, mut lease_cleanup } = opened;
        if let Some(expected_id) = req.provider_session_id.as_deref() {
            self.verify_opened_provider_session_id(
                &session,
                &mut lease_cleanup,
                expected_id,
                "ACP provider_session_id mismatch before prompt",
            )
            .await?;
        }
        let registered_generation_id = req.session_generation_id.clone();
        if let Some(generation_id) = registered_generation_id.as_ref() {
            self.register_live_session(generation_id.clone(), session.clone(), lease_cleanup.clone()).await;
        }

        let mut result = match session
            .prompt_with_progress_sink(&session_req, self.prompt_progress_sink())
            .await
        {
            Ok(result) => result,
            Err(err) => {
                self.remove_and_archive_failed_prompt(
                    &session,
                    &req,
                    registered_generation_id.as_deref(),
                    lease_cleanup,
                )
                .await;
                return Err(err);
            }
        };
        self.stage_session_store(&session, &req, registered_generation_id.as_deref(), &mut result, false).await;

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
        } else {
            let cleanup = match registered_generation_id.as_deref() {
                Some(id) => self.unregister_live_session(id).await,
                None => lease_cleanup,
            };
            let close_result = session.close_with_behavior(AcpSessionCloseBehavior::Delete).await;
            self.release_xcode_leases(cleanup).await;
            result.close_diagnostic = close_result?.diagnostic;
            result.session_generation_id = None;
        }
        result.reused_existing_session = false;
        result.runtime_tool_path_preflight_json = None;
        self.record_xcode_prompt_observations(&session_req, &result).await;
        Ok(result)
    }

    pub async fn provider_session_resurrection_capability(
        &self,
        provider: &str,
    ) -> Result<Option<ProviderSessionResurrectionCapability>> {
        let provider = canonical_acp_provider(provider);
        Ok(self.adapter_for(&provider).await?.provider_session_resurrection_capability())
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
        prepare_request_admission(&mut req, true)?;
        let _reservation = self.reserve_ordinary_startup(req.session_generation_id.as_deref()).await?;
        let provider = req.provider.clone();
        let adapter = self.adapter_for(&provider).await?;
        let capability = adapter
            .provider_session_resurrection_capability()
            .filter(|c| c.attach_resume_supported && c.identity_proof_supported)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "provider_session_resurrection_unsupported: adapter '{}' does not support provider-session resurrection",
                    provider
                )
            })?;
        let requested_provider_session_id = req
            .provider_session_id
            .clone()
            .filter(|v| !v.trim().is_empty())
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

        let mut opened = self
            .open_ordered_session_with_launch_observer(adapter, &req, launch_observer)
            .await?;
        let actual_provider_session_id = self
            .verify_opened_provider_session_id(
                &opened.session,
                &mut opened.lease_cleanup,
                &requested_provider_session_id,
                "provider_session_resurrection_identity_mismatch",
            )
            .await?;
        let managed_child_pid = opened.session.child_pid().await;
        self.register_live_session(session_generation_id.clone(), opened.session, opened.lease_cleanup).await;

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
            managed_process_group_id: managed_child_pid,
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
            .ensure_brokered_xcode_http_capability(req, &launch_spec, &self.provider_capability_cache)
            .await?;

        let attacher = read_rw(&self.xcode_broker_lease_attacher, "xcode broker lease attacher");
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
        self.attach_xcode_shim_runtime_if_needed(&session_req, &mut launch_spec).await?;

        let open_result: Result<AcpSessionHandle> = async {
            adapter.reject_unconverted_broker_intents(&session_req)?;
            attacher.warm_up_brokered_xcode_leases(&attachment.lease_ids).await?;
            let session_new_spec = adapter.prepare_session_new_spec(&session_req)?;
            if req.toolchain_go_scope_enabled {
                let toolchain_home = req.toolchain_home.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("toolchain_mapping_setup_failed for Go session scope: missing toolchain_home")
                })?;
                let session_gen_id = req.session_generation_id.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("toolchain_mapping_setup_failed for Go session scope: missing session_generation_id")
                })?;
                let result = crate::toolchain_mapper::prepare_toolchain_mapping(
                    Path::new(toolchain_home),
                    crate::toolchain_mapper::ToolchainFamily::Go,
                    session_gen_id,
                    crate::toolchain_mapper::DEFAULT_MIN_FREE_BYTES,
                )
                .map_err(|err| {
                    anyhow::anyhow!(
                        "toolchain_mapping_setup_failed for Go session scope: {}",
                        err.reason.as_str()
                    )
                })?;
                resources.add_cleanup_path(result.root);
                launch_spec.env.extend(result.env_vars);
            }
            launch_spec.cleanup_paths.extend(resources.commit());
            adapter
                .open_session_with_specs_and_launch_observer(
                    &session_req,
                    launch_spec,
                    session_new_spec,
                    launch_observer,
                )
                .await
        }
        .await;

        match open_result {
            Ok(session) => Ok(OpenedAcpSession { session, session_req, lease_cleanup }),
            Err(err) => {
                self.release_xcode_leases(lease_cleanup).await;
                Err(err)
            }
        }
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
        let config = read_rw(&self.xcode_shim_runtime, "xcode shim runtime").ok_or_else(|| {
            anyhow::anyhow!(
                "p051_xcode_shim_runtime_unavailable: provider requested Xcode shim injection but daemon did not configure a shim socket"
            )
        })?;
        let token_id = uuid::Uuid::new_v4().to_string();
        let token_secret = uuid::Uuid::new_v4().to_string();
        let lease_id = format!("xcode-shim-{token_id}");
        if let Some(invocation_id) = req.agent_execution_id {
            config.store.bind_xcode_shim_invocation(&token_id, invocation_id);
        }
        launch_spec.attach_xcode_shim_runtime(XcodeShimLaunchRuntime {
            token_id,
            token_secret,
            lease_id: lease_id.clone(),
            socket_path: config.socket_path,
            shim_dir: config.shim_dir,
            workspace_root: req.execution_root()?.to_owned(),
            agent_execution_id: req.agent_execution_id,
            store: config.store,
        });
        if let Some(agent_execution_id) = req.agent_execution_id {
            let runtime = launch_spec.xcode_shim_runtime.as_ref().expect("xcode shim runtime just attached");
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
        if let Err(err) = cleanup.attacher.release_brokered_xcode_leases(&cleanup.lease_ids).await {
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
        if req.xcode_shim_injection_signal || req.requires_xcode_host_execution {
            bail!("headless_shim_reuse_requires_fresh_session");
        }
        prepare_request_admission(&mut req, false)?;
        if self.live_sessions.lock().await.get(session_generation_id).is_some_and(AcpSessionHandle::is_source_confined) {
            bail!("source_session_reuse_denied");
        }
        let session = self.live_session(session_generation_id).await?;
        if session.is_source_confined() { bail!("source_session_reuse_denied"); }
        if let Some(expected_id) = req.provider_session_id.as_deref() {
            let actual_id = session.provider_session_id().await;
            if actual_id != expected_id {
                return Err(anyhow::anyhow!(
                    "{} for generation id '{}'",
                    provider_session_identity_mismatch_message(
                        "Live ACP session provider_session_id mismatch",
                        expected_id,
                        &actual_id,
                    ),
                    session_generation_id
                ));
            }
        }
        let lease_cleanup = self.live_xcode_leases.lock().await.get(session_generation_id).cloned();
        if self.headless_xcode_enabled()
            && req.session_generation_id.as_deref() != Some(session_generation_id)
        {
            bail!("headless_generation_mismatch");
        }
        reject_retired_provider(&req.provider)?;
        if let Some(cleanup) = lease_cleanup {
            cleanup.attacher.rebind_brokered_xcode_leases(&cleanup.lease_ids, &req).await?;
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
                self.remove_and_archive_failed_prompt(&session, &req, Some(session_generation_id), None).await;
                return Err(err);
            }
        };
        result.session_generation_id = Some(session_generation_id.to_string());
        result.reused_existing_session = true;
        self.stage_session_store(&session, &req, Some(session_generation_id), &mut result, true).await;
        self.record_xcode_prompt_observations(&req, &result).await;
        Ok(result)
    }

    async fn take_session_for_close(&self, generation: &str) -> (bool, Option<AcpSessionHandle>) {
        let mut sessions = self.live_sessions.lock().await;
        let cancelled_source = self.generation_reservations.cancel(generation);
        (cancelled_source, sessions.remove(generation))
    }

    /// Close and remove a live ACP session.
    pub async fn close_session(&self, session_generation_id: &str) -> Result<()> {
        let (cancelled_source, session) = self.take_session_for_close(session_generation_id).await;
        let lease_cleanup = self
            .live_xcode_leases
            .lock()
            .await
            .remove(session_generation_id);
        let Some(session) = session else {
            self.release_xcode_leases(lease_cleanup).await;
            if cancelled_source { return Ok(()); }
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
        let (cancelled_source, session) = self.take_session_for_close(session_generation_id).await;
        let lease_cleanup = self
            .live_xcode_leases
            .lock()
            .await
            .remove(session_generation_id);
        let Some(session) = session else {
            self.release_xcode_leases(lease_cleanup).await;
            if cancelled_source { return Ok(()); }
            bail!("No live ACP session registered for generation id '{session_generation_id}'");
        };
        session.request_close();
        self.release_xcode_leases(lease_cleanup).await;
        Ok(())
    }

    /// Close and remove all live ACP sessions.
    pub async fn close_all_sessions(&self) -> usize {
        let (mut closed, sessions) = {
            let mut live_sessions = self.live_sessions.lock().await;
            let cancelled_sources = self.generation_reservations.cancel_all();
            (cancelled_sources, std::mem::take(&mut *live_sessions))
        };
        let lease_cleanups = {
            let mut live_xcode_leases = self.live_xcode_leases.lock().await;
            std::mem::take(&mut *live_xcode_leases)
        };
        for cleanup in lease_cleanups.into_values() {
            self.release_xcode_leases(Some(cleanup)).await;
        }
        for (generation_id, session) in sessions {
            match session.close().await {
                Ok(_) => {
                    closed.insert(generation_id);
                }
                Err(error) => warn!(
                    session_generation_id = %generation_id,
                    "ACP live session close during shutdown failed: {error}"
                ),
            }
        }
        closed.len()
    }

    /// Route an execution request to the matching adapter or live session.
    pub fn execute(
        &self,
        req: ExecutionRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<ExecutionResult>> + '_>> {
        Box::pin(self.execute_inner(req, None))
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
        prepare_request_admission(&mut req, true)?;
        let runtime = self.headless_xcode_runtime();
        let needs_headless = !req.brokered_xcode_intents().is_empty()
            || req.xcode_shim_injection_signal
            || req.requires_xcode_host_execution;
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
            self.prompt_session(&session_generation_id, req.clone()).await
        } else {
            self.start_session_with_launch_observer(req.clone(), launch_observer).await
        };

        if let Err(error) = &result {
            self.record_xcode_broker_failure_observation(&req, error).await;
        }
        result
    }

    async fn record_xcode_broker_failure_observation(
        &self,
        req: &ExecutionRequest,
        error: &anyhow::Error,
    ) {
        let (Some(agent_execution_id), Some(intent)) = (
            req.agent_execution_id,
            req.brokered_xcode_intents().into_iter().next(),
        ) else {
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
        if let Err(sink_error) = self
            .xcode_runtime_observation_sink()
            .append_xcode_runtime_observation(agent_execution_id, update)
            .await
        {
            warn!(agent_execution_id = %agent_execution_id, error = %sink_error, "Failed to persist Xcode runtime observation");
        }
    }

    async fn record_xcode_prompt_observations(
        &self,
        req: &ExecutionRequest,
        result: &ExecutionResult,
    ) {
        let Some(agent_execution_id) = req.agent_execution_id.filter(|_| !result.xcode_shim_warning_events.is_empty()) else {
            return;
        };
        let sink = self.xcode_runtime_observation_sink();
        for warning in &result.xcode_shim_warning_events {
            let update = XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::Warning(warning.clone()));
            if let Err(sink_error) = sink.append_xcode_runtime_observation(agent_execution_id, update).await {
                warn!(agent_execution_id = %agent_execution_id, error = %sink_error, "Failed to persist Xcode residual path warning");
            }
        }
    }

    /// Register an additional adapter.
    pub fn register(&mut self, adapter: Arc<dyn AcpAdapter>) {
        self.source_installations.remove(adapter.provider_name());
        self.adapters.insert(adapter.provider_name().to_string(), adapter);
    }

    /// Create a manager pre-loaded with the given adapters.
    pub fn new_with_adapters(adapters: Vec<Arc<dyn AcpAdapter>>) -> Self {
        Self {
            adapters: adapters.into_iter().map(|a| (a.provider_name().to_string(), a)).collect(),
            generation_reservations: Default::default(),
            source_installations: HashMap::new(),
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
    std::env::var(name).ok().is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    })
}

struct OpenedAcpSession {
    session: AcpSessionHandle,
    session_req: ExecutionRequest,
    lease_cleanup: Option<BrokeredXcodeLeaseCleanup>,
}

fn xcode_failure_class_from_error(error: &anyhow::Error) -> XcodeRuntimeFailureClass {
    let message = error.to_string();
    const PATTERNS: &[(&str, XcodeRuntimeFailureClass)] = &[
        ("provider_http_mcp_unsupported", XcodeRuntimeFailureClass::ProviderHttpMcpUnsupported),
        ("xcode_mcp_registry_stale_stdio", XcodeRuntimeFailureClass::XcodeMcpRegistryStaleStdio),
        ("xcode_mcp_registry_ambiguous", XcodeRuntimeFailureClass::XcodeMcpRegistryAmbiguous),
        ("xcode_mcp_capacity_exhausted", XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted),
        ("xcode_mcp_initialize_timeout", XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout),
        ("xcode_mcp_action_required", XcodeRuntimeFailureClass::XcodeMcpActionRequired),
        ("xcode_mcp_first_connect_timeout", XcodeRuntimeFailureClass::XcodeMcpFirstConnectTimeout),
        ("pool_pid_drift", XcodeRuntimeFailureClass::PoolPidDrift),
        ("xcode_target_not_found", XcodeRuntimeFailureClass::XcodeTargetNotFound),
        ("xcode_target_ambiguous", XcodeRuntimeFailureClass::XcodeTargetAmbiguous),
        ("host_env_unavailable", XcodeRuntimeFailureClass::HostEnvUnavailable),
    ];
    PATTERNS
        .iter()
        .find_map(|(needle, class)| message.contains(needle).then_some(class.clone()))
        .unwrap_or(XcodeRuntimeFailureClass::BrokerInfrastructure)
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex as TokioMutex;

    static XCODE_BROKER_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct XcodeBrokerDisabledEnv(Option<std::ffi::OsString>);
    impl XcodeBrokerDisabledEnv {
        fn set(value: Option<&str>) -> Self {
            let previous = std::env::var_os("CHAINWORKS_XCODE_BROKER_DISABLED");
            match value {
                Some(v) => std::env::set_var("CHAINWORKS_XCODE_BROKER_DISABLED", v),
                None => std::env::remove_var("CHAINWORKS_XCODE_BROKER_DISABLED"),
            }
            Self(previous)
        }
    }
    impl Drop for XcodeBrokerDisabledEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("CHAINWORKS_XCODE_BROKER_DISABLED", v),
                None => std::env::remove_var("CHAINWORKS_XCODE_BROKER_DISABLED"),
            }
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
    struct InvocationBindingStore {
        bindings: std::sync::Mutex<Vec<(String, AgentExecutionId)>>,
    }
    impl XcodeShimGrantStore for InvocationBindingStore {
        fn bind_xcode_shim_invocation(&self, token_id: &str, invocation_id: AgentExecutionId) {
            self.bindings.lock().unwrap().push((token_id.to_owned(), invocation_id));
        }
        fn insert_xcode_shim_grant(&self, _record: crate::XcodeShimGrantRecord) {}
        fn set_xcode_shim_grant_active_prompt(&self, _: &str, _: bool) -> bool { false }
        fn remove_xcode_shim_grant(&self, _: &str) -> Option<crate::XcodeShimGrantRecord> { None }
    }

    struct ActiveProbeAdapter {
        runtime: Arc<HeadlessRuntime>,
        calls: AtomicUsize,
        entered: tokio::sync::Notify,
        wait: bool,
    }
    #[async_trait::async_trait]
    impl AcpAdapter for ActiveProbeAdapter {
        fn provider_name(&self) -> &str { "fixture" }
        async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.runtime
                .forward(req.agent_execution_id.unwrap(), serde_json::json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
                .await?;
            self.entered.notify_one();
            if self.wait {
                std::future::pending::<()>().await;
            }
            bail!("fixture_prompt_finished")
        }
    }

    struct RecordingLeaseAttacher(Arc<TokioMutex<Vec<String>>>);
    #[async_trait::async_trait]
    impl XcodeBrokerLeaseAttacher for RecordingLeaseAttacher {
        async fn attach_brokered_xcode_leases(&self, req: &ExecutionRequest) -> Result<BrokeredXcodeLeaseAttachment> {
            Ok(BrokeredXcodeLeaseAttachment::new(req.clone()))
        }
        async fn rebind_brokered_xcode_leases(&self, _: &[String], req: &ExecutionRequest) -> Result<()> {
            self.0.lock().await.push(format!("rebind:{}", req.provider));
            Ok(())
        }
        async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> Result<()> {
            self.0.lock().await.extend_from_slice(lease_ids);
            Ok(())
        }
    }

    struct SpawnMarkerAdapter { script_path: String }
    #[async_trait::async_trait]
    impl AcpAdapter for SpawnMarkerAdapter {
        fn provider_name(&self) -> &str { "fixture" }
        fn prepare_launch_spec(&self, _: &ExecutionRequest, _: &mut LaunchResourceGuard) -> Result<AcpLaunchSpec> {
            Ok(AcpLaunchSpec::new(&self.script_path))
        }
        fn prepare_session_new_spec(&self, _: &ExecutionRequest) -> Result<AcpSessionNewSpec> {
            Ok(AcpSessionNewSpec::new("fixture-model", "default"))
        }
    }

    struct AdmissionProbeAdapter { provider: &'static str, calls: Arc<AtomicUsize> }
    #[async_trait::async_trait]
    impl AcpAdapter for AdmissionProbeAdapter {
        fn provider_name(&self) -> &str { self.provider }
        async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ExecutionResult::new(req.agent_execution_id.unwrap(), AgentStatus::Completed))
        }
    }

    fn request_with_go_toolchain_scope() -> ExecutionRequest {
        ExecutionRequest {
            run_id: domain::ids::RunId::new(),
            stage_id: "stage_go".into(),
            attempt_number: 1,
            agent_id: "agent_go".into(),
            provider: "fixture".into(),
            workspace_root: "/tmp/workspace".into(),
            prompt: "prompt".into(),
            session_generation_id: Some("generation-go".into()),
            legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
            owner_kind: "stage_execution".into(),
            toolchain_home: Some("/tmp/toolchain-home".into()),
            toolchain_go_scope_enabled: true,
            ..crate::test_requests::execution_request()
        }
    }

    fn active_probe(runtime: &Arc<HeadlessRuntime>, wait: bool) -> Arc<ActiveProbeAdapter> {
        Arc::new(ActiveProbeAdapter {
            runtime: runtime.clone(),
            calls: 0.into(),
            entered: tokio::sync::Notify::new(),
            wait,
        })
    }

    fn headless_manager(
        fixture: &crate::xcode_broker::headless_fixture::Fixture,
        adapters: Vec<Arc<dyn AcpAdapter>>,
    ) -> AcpRuntimeManager {
        let manager = AcpRuntimeManager::new_with_adapters(adapters);
        manager.set_headless_xcode_runtime(fixture.runtime.clone());
        manager
    }

    async fn assert_disabled_preparation(invalid_selector: bool) {
        let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
        let manager = headless_manager(&fixture, Vec::new());
        let req = fixture.request();
        let mut input = fixture.input(&req);
        if invalid_selector {
            input.project_selector = Some("missing-project.xcodeproj".into());
        }
        let error = {
            let _lock = XCODE_BROKER_ENV_LOCK.lock().unwrap();
            let _disabled = XcodeBrokerDisabledEnv::set(Some("1"));
            manager.prepare_headless_xcode(input, fixture.journal.clone()).await.err().map(|e| e.to_string())
        };
        assert!(manager.headless_xcode_enabled(), "disabled production must not become fixture fallback");
        assert!(error.as_deref().is_some_and(|e| e.starts_with("xcode_mcp_broker_disabled:")), "unexpected result: {error:?}");
        assert_eq!(fixture.host.opens.load(Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    fn spawn_marker_script(tmp: &tempfile::TempDir, marker: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let script = tmp.path().join("spawn_marker.sh");
        std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display())).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    async fn assert_go_toolchain_scope_fails_before_launch(mutate: impl FnOnce(&tempfile::TempDir, &mut ExecutionRequest)) {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("spawned.txt");
        let adapter = Arc::new(SpawnMarkerAdapter { script_path: spawn_marker_script(&tmp, &marker) });
        let manager = AcpRuntimeManager::new_with_adapters(vec![adapter]);
        let mut req = request_with_go_toolchain_scope();
        mutate(&tmp, &mut req);
        let err = manager.start_session(req).await.expect_err("must fail closed");
        assert!(err.to_string().contains("toolchain_mapping_setup_failed for Go session scope"), "{err}");
        assert!(!marker.exists(), "manager must fail before spawning provider subprocess");
    }

    #[tokio::test]
    async fn headless_shim_binds_invocation_before_exposing_launch_runtime() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().unwrap();
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let store = Arc::new(InvocationBindingStore::default());
        manager.set_xcode_shim_runtime(store.clone(), "/tmp/fixture-shim.sock", "/tmp/fixture-shims");
        let mut req = request_with_go_toolchain_scope();
        req.agent_execution_id = Some(AgentExecutionId::new());
        req.requires_xcode_host_execution = true;
        let mut launch_spec = AcpLaunchSpec::new("fixture-not-launched");
        manager.attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec).await.unwrap();
        let runtime = launch_spec.xcode_shim_runtime.unwrap();
        assert_eq!(store.bindings.lock().unwrap().as_slice(), &[(runtime.token_id, req.agent_execution_id.unwrap())]);
    }

    #[tokio::test]
    async fn headless_shim_reuse_is_rejected_before_live_session_lookup() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        for (injection, host_execution) in [(true, false), (false, true)] {
            let mut req = request_with_go_toolchain_scope();
            req.xcode_shim_injection_signal = injection;
            req.requires_xcode_host_execution = host_execution;
            assert_eq!(
                manager.prompt_session("not-live", req).await.unwrap_err().to_string(),
                "headless_shim_reuse_requires_fresh_session"
            );
        }
    }

    #[tokio::test]
    async fn headless_kill_switch_rejects_before_project_resolution() {
        assert_disabled_preparation(true).await;
    }

    #[tokio::test]
    async fn headless_kill_switch_performs_no_preparation_effects() {
        assert_disabled_preparation(false).await;
    }

    #[tokio::test]
    async fn headless_kill_switch_denies_launch_paths_and_shim_attachment() {
        for configured in [false, true] {
            for (injection, host_execution) in [(true, false), (false, true)] {
                let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
                let adapter = active_probe(&fixture.runtime, false);
                let manager = AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]);
                if configured {
                    manager.set_headless_xcode_runtime(fixture.runtime.clone());
                }
                let store = Arc::new(InvocationBindingStore::default());
                manager.set_xcode_shim_runtime(store.clone(), "/tmp/fixture-shim.sock", "/tmp/fixture-shims");
                let mut req = fixture.request();
                req.mcp_servers.clear();
                req.xcode_shim_injection_signal = injection;
                req.requires_xcode_host_execution = host_execution;
                let mut spec = AcpLaunchSpec::new("fixture-never-launched");
                let errors = {
                    let _lock = XCODE_BROKER_ENV_LOCK.lock().unwrap();
                    let _disabled = XcodeBrokerDisabledEnv::set(Some("1"));
                    [
                        manager.execute(req.clone()).await.map(|_| ()),
                        manager.start_session(req.clone()).await.map(|_| ()),
                        manager.prompt_session("not-live", req.clone()).await.map(|_| ()),
                        manager.attach_provider_session_for_resurrection(req.clone()).await.map(|_| ()),
                        manager.attach_xcode_shim_runtime_if_needed(&req, &mut spec).await,
                    ]
                    .map(|r| r.err().map(|e| e.to_string()))
                };
                for error in errors {
                    assert!(
                        error.as_deref().is_some_and(|e| e.starts_with("xcode_mcp_broker_disabled:")),
                        "configured={configured}, injection={injection}: {error:?}"
                    );
                }
                assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
                assert!(spec.xcode_shim_runtime.is_none());
                assert!(store.bindings.lock().unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn headless_execute_checks_commit_before_adapter_execution() {
        let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
        let adapter = active_probe(&fixture.runtime, false);
        let manager = headless_manager(&fixture, vec![adapter.clone()]);
        let mut req = fixture.request();
        req.mcp_servers.clear();
        req.requires_xcode_host_execution = true;
        assert!(manager.execute(req).await.is_err());
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn headless_execute_keeps_active_guard_until_error_or_cancellation() {
        for wait in [false, true] {
            let fixture = crate::xcode_broker::headless_fixture::Fixture::new();
            let adapter = active_probe(&fixture.runtime, wait);
            let manager = headless_manager(&fixture, vec![adapter.clone()]);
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
                assert_eq!(manager.execute(req.clone()).await.unwrap_err().to_string(), "fixture_prompt_finished");
            }
            assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
            assert!(fixture.runtime.forward(req.agent_execution_id.unwrap(), serde_json::json!({"jsonrpc":"2.0","id":2,"method":"ping"})).await.is_err());
            assert!(fixture.runtime.validate_committed(&req).is_err());
            drop(prepared);
        }
    }

    #[test]
    fn returns_configured_xcode_runtime_observation_sink() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let sink: Arc<dyn XcodeRuntimeObservationSink> = Arc::new(RecordingObservationSink::default());
        manager.set_xcode_runtime_observation_sink(sink.clone());
        assert!(Arc::ptr_eq(&sink, &manager.xcode_runtime_observation_sink()));
    }

    #[test]
    fn keep_alive_request_preserves_failed_prompt_for_output_repair() {
        assert!(should_keep_session_alive_after_prompt(true, &AgentStatus::Failed));
        assert!(should_keep_session_alive_after_prompt(true, &AgentStatus::Completed));
        assert!(!should_keep_session_alive_after_prompt(false, &AgentStatus::Failed));
    }

    #[test]
    fn provider_session_id_ref_is_stable_and_redacted() {
        let raw = "claude-provider-session-secret-123";
        let first = provider_session_id_ref(raw);
        assert_eq!(first, provider_session_id_ref(raw));
        assert!(first.starts_with("sha256:") && first.len() == "sha256:".len() + 64 && !first.contains(raw));
    }

    #[test]
    fn provider_session_identity_mismatch_message_omits_raw_handles() {
        let (expected, actual) = ("claude-expected-session-secret", "claude-actual-session-secret");
        let msg = provider_session_identity_mismatch_message(
            "provider_session_resurrection_identity_mismatch",
            expected,
            actual,
        );
        assert!(msg.contains("provider_session_resurrection_identity_mismatch"));
        assert!(msg.contains("expected_ref 'sha256:") && msg.contains("actual_ref 'sha256:"));
        assert!(!msg.contains(expected) && !msg.contains(actual), "{msg}");
    }

    #[tokio::test]
    async fn required_worktree_fails_before_new_reuse_or_resurrection() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let mut req = request_with_go_toolchain_scope();
        req.worktree_strategy = Some("shared_implementation_worktree".into());
        for result in [
            manager.start_session(req.clone()).await.map(|_| ()),
            manager.prompt_session("nonexistent", req.clone()).await.map(|_| ()),
            manager.attach_provider_session_for_resurrection(req).await.map(|_| ()),
        ] {
            assert!(result.unwrap_err().to_string().contains("missing_required_worktree"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn go_toolchain_scope_enabled_without_toolchain_home_fails_before_launch() {
        assert_go_toolchain_scope_fails_before_launch(|_, req| req.toolchain_home = None).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn go_toolchain_scope_enabled_without_session_generation_id_fails_before_launch() {
        assert_go_toolchain_scope_fails_before_launch(|tmp, req| {
            req.toolchain_home = Some(tmp.path().join("toolchains").to_string_lossy().into_owned());
            req.session_generation_id = None;
        })
        .await;
    }

    #[tokio::test]
    async fn close_session_releases_orphaned_xcode_lease_cleanup_when_live_session_is_missing() {
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let released = Arc::new(TokioMutex::new(Vec::new()));
        manager.live_xcode_leases.lock().await.insert(
            "generation-orphaned".into(),
            BrokeredXcodeLeaseCleanup {
                attacher: Arc::new(RecordingLeaseAttacher(Arc::clone(&released))),
                lease_ids: vec!["lease-orphaned".into()],
            },
        );
        let result = manager.close_session("generation-orphaned").await;
        assert!(result.as_ref().is_err_and(|e| e.to_string().contains("No live ACP session")));
        assert_eq!(released.lock().await.as_slice(), ["lease-orphaned"]);
        assert!(manager.live_xcode_leases.lock().await.get("generation-orphaned").is_none());
    }

    #[tokio::test]
    async fn broker_disabled_env_rejects_required_xcode_shim_injection() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().expect("env lock poisoned");
        let _disabled = XcodeBrokerDisabledEnv::set(Some("1"));
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let mut launch_spec = AcpLaunchSpec::new("/bin/sh");
        let mut req = request_with_go_toolchain_scope();
        req.provider = "claude".into();
        req.xcode_shim_injection_signal = true;
        req.requires_xcode_host_execution = true;
        let result = manager.attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec).await;
        assert!(result.unwrap_err().to_string().starts_with("xcode_mcp_broker_disabled:"));
        assert!(launch_spec.xcode_shim_runtime.is_none());
        assert!(launch_spec.env.iter().all(|(name, _)| !name.starts_with("CHAINWORKS_XCODE_SHIM_")));
    }

    #[tokio::test]
    async fn xcode_shim_runtime_attachment_is_persisted_as_observation() {
        let _guard = XCODE_BROKER_ENV_LOCK.lock().expect("env lock poisoned");
        let _cleared = XcodeBrokerDisabledEnv::set(None);
        let manager = AcpRuntimeManager::new_with_adapters(Vec::new());
        let sink = Arc::new(RecordingObservationSink::default());
        manager.set_xcode_runtime_observation_sink(sink.clone());
        manager.set_xcode_shim_runtime(
            Arc::new(InvocationBindingStore::default()),
            "/tmp/chainworks-test-xcode-shim.sock",
            "/tmp/chainworks-test-xcode-shims",
        );
        let agent_execution_id = AgentExecutionId::new();
        let mut req = request_with_go_toolchain_scope();
        req.agent_execution_id = Some(agent_execution_id);
        req.provider = "junie".into();
        req.requires_xcode_host_execution = true;
        req.worktree_root = Some("/tmp/read-only-worktree".into());
        req.worktree_strategy = Some("shared_implementation_worktree".into());
        let mut launch_spec = AcpLaunchSpec::new("/bin/sh");
        manager.attach_xcode_shim_runtime_if_needed(&req, &mut launch_spec).await.expect("xcode shim attach");
        let runtime = launch_spec.xcode_shim_runtime.as_ref().expect("requires_xcode_host_execution must inject shim runtime");
        let updates = sink.updates.lock().await;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, agent_execution_id);
        match &updates[0].1 {
            XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::ShimRuntimeAttached(event)) => {
                assert_eq!(event.source, "xcode_shim_runtime");
                assert_eq!(event.reason, "requires_xcode_host_execution");
                assert_eq!(event.workspace_root, "/tmp/read-only-worktree");
                assert_eq!(runtime.workspace_root, "/tmp/read-only-worktree");
                assert_eq!(event.lease_id, runtime.lease_id);
                assert_eq!(event.agent_execution_id.as_deref(), Some(agent_execution_id.to_string().as_str()));
            }
            other => panic!("unexpected xcode observation update: {other:?}"),
        }
    }

    #[test]
    fn only_supported_provider_aliases_resolve_to_live_adapters() {
        let manager = AcpRuntimeManager::new();
        for active in ["claude_acp", "codex_acp", "antigravity_acp"] {
            assert!(manager.get_adapter(active).is_some(), "{active}");
        }
        for retired in ["gemini", "gemini_acp", "gemini_cli", "gemini_cli_acp", "auggie_acp", "junie_acp"] {
            assert!(manager.get_adapter(retired).is_none(), "{retired}");
        }
    }

    #[tokio::test]
    async fn retired_providers_cannot_start_even_when_adapters_are_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let mut accepted = Vec::new();
        for (alias, canonical) in [("junie", "junie"), ("junie_acp", "junie"), ("auggie", "auggie"), ("auggie_acp", "auggie")] {
            let calls = Arc::new(AtomicUsize::new(0));
            let mut manager = AcpRuntimeManager::new_with_adapters(Vec::new());
            manager.register(Arc::new(AdmissionProbeAdapter { provider: canonical, calls: calls.clone() }));
            let req = ExecutionRequest {
                agent_execution_id: Some(AgentExecutionId::new()),
                provider: alias.into(),
                workspace_root: tmp.path().to_string_lossy().into_owned(),
                ..crate::test_requests::execution_request()
            };
            match manager.start_session(req).await {
                Ok(_) => accepted.push(alias),
                Err(error) => assert_eq!(error.to_string(), format!("No adapter registered for provider '{canonical}'")),
            }
            if calls.load(Ordering::SeqCst) != 0 {
                accepted.push(canonical);
            }
        }
        assert!(accepted.is_empty(), "retired providers reached registered adapters: {accepted:?}");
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
            let calls = Arc::new(AtomicUsize::new(0));
            let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(AdmissionProbeAdapter {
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
            assert_eq!(calls.load(Ordering::SeqCst), 1);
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
            .args(["-u"])
            .arg(&script)
            .arg(&marker)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let session = crate::session::AcpSession::start(child, &req, &Default::default()).await.unwrap();
        let manager = AcpRuntimeManager::new();
        manager.live_sessions.lock().await.insert("retirement-generation".into(), AcpSessionHandle::new(session));
        let lease_events = Arc::new(TokioMutex::new(Vec::new()));
        manager.live_xcode_leases.lock().await.insert(
            "retirement-generation".into(),
            BrokeredXcodeLeaseCleanup {
                attacher: Arc::new(RecordingLeaseAttacher(lease_events.clone())),
                lease_ids: vec!["retirement-lease".into()],
            },
        );
        for (alias, canonical) in [("junie_acp", "junie"), ("auggie", "auggie")] {
            let retired = ExecutionRequest { provider: alias.into(), reuse_existing_session: true, ..req.clone() };
            assert_eq!(
                manager.prompt_session("missing-generation", retired.clone()).await.unwrap_err().to_string(),
                "No live ACP session registered for generation id 'missing-generation'"
            );
            assert!(
                manager
                    .prompt_session("retirement-generation", ExecutionRequest { provider_session_id: Some("wrong-provider-session".into()), ..retired.clone() })
                    .await
                    .unwrap_err()
                    .to_string()
                    .starts_with("Live ACP session provider_session_id mismatch")
            );
            assert!(
                manager
                    .prompt_session("retirement-generation", ExecutionRequest { worktree_strategy: Some("shared_implementation_worktree".into()), ..retired.clone() })
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("missing_required_worktree")
            );
            assert_eq!(
                manager.execute(retired).await.expect_err("retired provider must not reuse live Claude handle").to_string(),
                format!("No adapter registered for provider '{canonical}'")
            );
            assert!(manager.has_live_session("retirement-generation", Some("live-claude")).await);
            assert!(!marker.exists(), "retired request reached the provider prompt");
            assert!(lease_events.lock().await.is_empty(), "retired request rebound or released a lease");
        }
        let result = manager.execute(ExecutionRequest { reuse_existing_session: true, ..req }).await.unwrap();
        assert_eq!(result.status, AgentStatus::Completed);
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "prompt\n");
        assert_eq!(*lease_events.lock().await, ["rebind:claude"]);
        manager.close_session("retirement-generation").await.unwrap();
    }
}
