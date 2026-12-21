//! Fresh, source-only process authority. No serialized request can construct a proof.
mod cleanup;
mod closure;
mod launch;
mod native;
mod preparation;
mod prompt;
pub use prompt::{PromptHandoff, PromptProgress};
mod restart;
mod runtime;
pub use restart::{reconcile_source_cleanup, reconcile_source_creation};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use crate::manager::AcpRuntimeManager;
use crate::{AcpSession, AcpSessionHandle, ExecutionRequest, ExecutionResult};
pub use cleanup::{
    pending_source_drains, SourceCleanupManifest, SourceDirectoryIdentity, SourceDrainStatus,
};
pub use launch::{PreparedSourceConfinedLaunch, SourceProviderInstallation};
pub use native::SourceProcessIdentity;
pub use runtime::{SourceBridgeInstallation, SourceBrokerAttachment, SourceRuntime, SourceRuntimePlan};

#[derive(Clone, Debug, Serialize)]
pub struct SourceManifest {
    pub scope_id: String,
    pub provider: String,
    pub agent_execution_id: domain::ids::AgentExecutionId,
    pub lifetime_label: domain::ids::AgentExecutionId,
    pub profile_sha256: String,
    pub runtime_sha256: String,
    pub args_sha256: String,
    pub session_configuration_sha256: String,
    pub environment_hmac_sha256: String,
    pub cwd: std::path::PathBuf,
    pub prompt_blocks_sha256: String,
    pub request_sha256: String,
}

impl SourceManifest {
    pub fn matches_request(&self, req: &ExecutionRequest) -> Result<bool> {
        Ok(self.request_sha256 == digest(serde_json::to_vec(req)?)
            && self.prompt_blocks_sha256 == prompt_digest(req)?)
    }
}

/// Carries the observed kernel identity, an immutable launch and its revocation state.
#[derive(Clone)]
pub struct ObservedSourceConfinement {
    prepared: Arc<PreparedSourceConfinedLaunch>,
    identity: SourceProcessIdentity,
}
impl ObservedSourceConfinement {
    pub fn identity(&self) -> &SourceProcessIdentity {
        &self.identity
    }
    pub fn manifest(&self) -> &SourceManifest {
        &self.prepared.manifest
    }
    pub fn runtime(&self) -> &Arc<SourceRuntime> {
        &self.prepared.runtime
    }
    pub fn authorize_socket_peer(&self, fd: BorrowedFd<'_>) -> Result<SourceProcessIdentity> {
        ensure!(self.is_active(), "source_scope_revoked");
        let peer = native::verify_peer(fd, &self.identity, self.manifest().lifetime_label)?;
        ensure!(self.is_active(), "source_scope_revoked");
        Ok(peer)
    }
    fn verify_live_root(&self) -> Result<()> {
        ensure!(
            self.is_active()
                && native::identity(self.identity.pid)? == self.identity
                && crate::p114_lifetime::contains_process(
                    self.manifest().lifetime_label,
                    self.identity.pid as i32
                ) == Some(true)
                && native::identity(self.identity.pid)? == self.identity,
            "source_root_identity_changed"
        );
        Ok(())
    }
    pub fn is_active(&self) -> bool {
        !self.runtime().revoked.load(Ordering::Acquire)
    }
    pub fn revoke(&self) {
        self.runtime().revoke();
    }
}

#[async_trait::async_trait]
pub trait SourceConfinementObserver: Send + Sync {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()>;
    async fn before_prompt(&self, request: &ExecutionRequest) -> Result<()>;
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress>;
    async fn revoked(&self, reason: &str);
}

pub(crate) struct PromptGate {
    proof: ObservedSourceConfinement,
    observer: Arc<dyn SourceConfinementObserver>,
    original: ExecutionRequest,
    used: AtomicBool,
}
impl Drop for PromptGate {
    fn drop(&mut self) {
        self.proof.runtime().drain();
    }
}
impl PromptGate {
    pub(crate) async fn before_prompt(&self, req: &ExecutionRequest) -> Result<()> {
        ensure!(
            !self.used.swap(true, Ordering::AcqRel),
            "source_session_reuse_denied"
        );
        ensure!(self.proof.is_active(), "source_scope_revoked");
        self.proof.prepared.verify_unchanged().await?;
        self.proof.verify_live_root()?;
        ensure!(
            prompt_digest(req)? == self.proof.manifest().prompt_blocks_sha256,
            "source_prompt_commitment_changed"
        );
        self.observer.before_prompt(&self.original).await?;
        // Policy authorization can suspend. A descendant can keep the stdin pipe
        // open after the observed root exits, so pipe writability is insufficient.
        self.proof.verify_live_root()
    }
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

fn prompt_digest(req: &ExecutionRequest) -> Result<String> {
    Ok(digest(serde_json::to_vec(
        &crate::input_context::prompt_blocks(req),
    )?))
}

struct RevokeOnDrop {
    runtime: Arc<SourceRuntime>,
    observer: Arc<dyn SourceConfinementObserver>,
    notified: bool,
}
impl RevokeOnDrop {
    async fn finish(&mut self, reason: &str) {
        self.runtime.revoke();
        if reason == "dispatch_failed" {
            self.runtime.drain();
        }
        self.observer.revoked(reason).await;
        self.notified = true;
    }
}
impl Drop for RevokeOnDrop {
    fn drop(&mut self) {
        self.runtime.revoke();
        if !self.notified {
            self.runtime.drain();
            let observer = self.observer.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move { observer.revoked("cancelled").await });
            }
        }
    }
}

struct SourceCancellation {
    runtime: Arc<SourceRuntime>,
    close: tokio::sync::watch::Sender<bool>,
}
#[derive(Default)]
pub(crate) struct GenerationReservations(
    std::sync::Mutex<std::collections::HashMap<String, Option<SourceCancellation>>>,
);

pub(crate) struct Registration<'a> {
    reservations: &'a GenerationReservations,
    generation: String,
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.reservations.0.lock().unwrap().remove(&self.generation);
    }
}
impl GenerationReservations {
    fn reserve(
        &self,
        generation: &str,
        source: Option<SourceCancellation>,
    ) -> Result<Registration<'_>> {
        let mut active = self.0.lock().unwrap();
        ensure!(
            !active.contains_key(generation),
            "session_generation_already_registered"
        );
        active.insert(generation.into(), source);
        Ok(Registration {
            reservations: self,
            generation: generation.into(),
        })
    }
    pub(crate) fn cancel(&self, generation: &str) -> bool {
        let active = self.0.lock().unwrap();
        if let Some(Some(source)) = active.get(generation) {
            source.runtime.revoke();
            source.close.send_replace(true);
            return true;
        }
        false
    }
    pub(crate) fn cancel_all(&self) -> std::collections::HashSet<String> {
        let active = self.0.lock().unwrap();
        let mut closed = std::collections::HashSet::new();
        for (generation, source) in active.iter() {
            if let Some(source) = source {
                source.runtime.revoke();
                source.close.send_replace(true);
                closed.insert(generation.clone());
            }
        }
        closed
    }
}
impl AcpRuntimeManager {
    /// Every startup owns the generation from before spawn through live handle
    /// insertion. Competing startup can observe either reservation or kept handle.
    async fn reserve_startup(
        &self,
        generation: &str,
        source: Option<SourceCancellation>,
    ) -> Result<Registration<'_>> {
        let registration = self.generation_reservations.reserve(generation, source)?;
        ensure!(
            !self.live_sessions.lock().await.contains_key(generation),
            "session_generation_already_registered"
        );
        Ok(registration)
    }
    pub(crate) async fn reserve_ordinary_startup(
        &self,
        generation: Option<&str>,
    ) -> Result<Option<Registration<'_>>> {
        match generation {
            Some(id) => Ok(Some(self.reserve_startup(id, None).await?)),
            None => Ok(None),
        }
    }

    /// Trusted startup configuration for an explicitly reviewed broker-only package.
    /// No ordinary adapter or serialized work item implicitly opts into this route.
    pub fn install_broker_only_source_provider(
        &mut self,
        provider: &str,
        expected_peer_sha256: &str,
    ) -> Result<()> {
        ensure!(
            matches!(provider, "codex" | "claude" | "antigravity"),
            "source_provider_unsupported"
        );
        let adapter = self
            .get_adapter(provider)
            .context("source_provider_unsupported")?;
        let path = Path::new(
            adapter
                .source_executable()
                .context("source_provider_unsupported")?,
        );
        let installation = SourceProviderInstallation::pin(path, expected_peer_sha256)?;
        self.source_installations
            .insert(provider.into(), installation);
        Ok(())
    }
    pub fn source_provider_installation(
        &self,
        provider: &str,
    ) -> Option<&SourceProviderInstallation> {
        self.source_installations.get(provider)
    }

    pub async fn execute_source_confined(
        &self,
        req: ExecutionRequest,
        runtime: Arc<SourceRuntime>,
        attachment: SourceBrokerAttachment,
        observer: Arc<dyn SourceConfinementObserver>,
    ) -> Result<ExecutionResult> {
        runtime.claim_once()?;
        let mut revoke = RevokeOnDrop {
            runtime: runtime.clone(),
            observer: observer.clone(),
            notified: false,
        };
        let outcome = async {
            let generation = req
                .session_generation_id
                .as_deref()
                .context("source_generation_missing")?;
            let (close_tx, mut close) = tokio::sync::watch::channel(false);
            let _reservation = self
                .reserve_startup(
                    generation,
                    Some(SourceCancellation {
                        runtime: runtime.clone(),
                        close: close_tx,
                    }),
                )
                .await?;
            let publication_close = close.clone();
            tokio::select! {
                biased;
                _ = close.changed() => Err(anyhow::anyhow!("source_session_closed")),
                outcome = self.run_source_confined(req, runtime, attachment, observer, publication_close) => outcome,
            }
        }
        .await;
        revoke
            .finish(if outcome.is_ok() {
                "prompt_complete"
            } else {
                "dispatch_failed"
            })
            .await;
        outcome
    }

    async fn run_source_confined(
        &self,
        req: ExecutionRequest,
        runtime: Arc<SourceRuntime>,
        attachment: SourceBrokerAttachment,
        observer: Arc<dyn SourceConfinementObserver>,
        close: tokio::sync::watch::Receiver<bool>,
    ) -> Result<ExecutionResult> {
        launch::validate_request(&req)?;
        let adapter = self
            .get_adapter(&req.provider)
            .context("source_provider_unsupported")?;
        let executable = adapter
            .source_executable()
            .context("source_provider_unsupported")?;
        let pin = self
            .source_provider_installation(&req.provider)
            .context("source_broker_only_installation_missing")?;
        let source = Path::new(executable).to_path_buf();
        let pin = pin.clone();
        let (req, mut prepared) = preparation::run(move || {
            let prepared =
                PreparedSourceConfinedLaunch::prepare(&req, runtime, attachment, &source, &pin)?;
            Ok((req, prepared))
        })
        .await?;
        let wire = prepared.wire_request(&req)?;
        let config = adapter.prepare_session_new_spec(&wire)?;
        prepared.manifest.session_configuration_sha256 = digest(serde_json::to_vec(&(
            crate::transport::build_session_new_params(&wire, &config.as_config())?,
            &config.exact_best_effort_config_options,
            &config.config_options,
            &config.required_config_options,
            config.set_mode_after_session_new,
        ))?);
        let prepared = Arc::new(prepared);
        prepared.verify_unchanged().await?;
        let child = prepared.spawn()?;
        let pid = child.id().context("source_root_pid_missing")?;
        let identity = prepared.observe(pid).await?;
        let runtime = prepared.runtime.clone();
        let proof = ObservedSourceConfinement { prepared, identity };
        observer.observed(proof.clone()).await?;
        ensure!(proof.is_active(), "source_scope_revoked");
        let mut session = AcpSession::start(child, &wire, &config.as_config()).await?;
        session.bind_source_gate(PromptGate {
            proof,
            observer,
            original: req.clone(),
            used: AtomicBool::new(false),
        });
        let handle = AcpSessionHandle::new(session);
        let mut result = handle
            .prompt_with_progress_sink(&wire, self.prompt_progress_sink())
            .await?;
        runtime.revoke();
        if req.keep_session_alive {
            let generation = req
                .session_generation_id
                .context("source_generation_missing")?;
            let mut sessions = self.live_sessions.lock().await;
            // Close sets this generation's signal under the same lock. Normal
            // prompt completion also revokes broker authority, but can keep a handle.
            ensure!(!*close.borrow(), "source_session_closed");
            sessions.insert(generation.clone(), handle);
            result.session_generation_id = Some(generation);
        } else {
            handle.close().await?;
        }
        Ok(result)
    }
}
