//! Private execution-bound Forge transport. Only the daemon can create a scope.
//! Durable diagnostics cannot recreate an ACP proof or a live endpoint.
mod client;
mod identity;
mod protocol;
mod server;
#[cfg(test)]
mod tests;
pub use client::run_execution_broker_stdio;
pub use identity::current_controller_identity;

use acp::source_confinement::{SourceBridgeInstallation, SourceProcessIdentity};
use acp::{
    ExecutionRequest, ObservedSourceConfinement, SourceBrokerAttachment, SourceConfinementObserver,
    SourceRuntime,
};
use anyhow::{ensure, Context, Result};
use db::repos::{
    execution_source_scopes::{
        ActiveWorkflowExecution, DirectoryIdentity, ObservationReceipt, ProcessIdentity,
        RuntimeLayout, ScopeController, ScopeRecord,
    },
};
#[cfg(test)]
use db::repos::review_source_access;
use domain::review_context::SourceReference;
#[cfg(test)]
use sqlx::PgPool;
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{watch, Semaphore},
};

const FRAME_LIMIT: usize = 64 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(10);

pub struct ExecutionBrokerScope {
    record: Arc<ScopeRecord>,
    durable_closed: std::sync::atomic::AtomicBool,
    prompt_admitted: std::sync::atomic::AtomicBool,
    epoch: uuid::Uuid,
    runtime: Arc<SourceRuntime>,
    request: ExecutionRequest,
    sources: Vec<SourceReference>,
    proof: OnceLock<ObservedSourceConfinement>,
    close: watch::Sender<bool>,
    #[cfg(test)]
    hooks: tests::Hooks,
    operations: Arc<Semaphore>,
    listener: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

pub(crate) fn identity_receipt(identity: &SourceProcessIdentity) -> ProcessIdentity {
    ProcessIdentity {
        pid: identity.pid,
        uid: identity.uid,
        parent_pid: identity.parent_pid,
        process_group_id: identity.process_group_id,
        start_seconds: identity.start_seconds,
        start_micros: identity.start_micros,
        executable: identity.executable.clone(),
    }
}

impl ExecutionBrokerScope {
    pub async fn prepare(
        controller: &ScopeController,
        active: ActiveWorkflowExecution,
        runtime: Arc<SourceRuntime>,
        request: &ExecutionRequest,
        mut sources: Vec<SourceReference>,
        bridge: Arc<SourceBridgeInstallation>,
    ) -> Result<(Arc<Self>, SourceBrokerAttachment)> {
        let facts = active.facts();
        ensure!(
            request.run_id == facts.run_id
                && request.stage_id == facts.stage_id
                && request.stage_execution_id.as_deref() == Some(&facts.stage_execution_id)
                && request
                    .agent_execution_id
                    .is_some_and(|id| id.to_string() == facts.agent_execution_id)
                && request.agent_id == facts.agent_id
                && request.provider == facts.provider
                && facts.session_generation_id.is_some()
                && facts.session_generation_id == request.session_generation_id
                && request.owner_kind == "stage_execution"
                && request
                    .owner_id
                    .as_ref()
                    .is_none_or(|id| id == &facts.stage_execution_id),
            "source_execution_binding_mismatch"
        );
        // Manifest records are in-process host data; serde deliberately skips their bodies.
        // Match every delivered body separately and include all declared visible inputs in policy.
        let records = request
            .input_manifest
            .as_ref()
            .and_then(|m| m.workflow_records())
            .context("source_manifest_missing")?;
        for entry in records {
            ensure!(
                !entry.name.starts_with("retained_draft/")
                    && db::evidence_spool::sha256_hex(entry.content.as_bytes()) == entry.sha256,
                "source_record_integrity"
            );
            let r = SourceReference {
                run_id: facts.run_id,
                name: entry.name.clone(),
                producing_generation: entry.generation,
                source_sha256: entry.sha256.clone(),
            };
            ensure!(
                facts.visible_inputs.get(&r.name) == Some(&r) || sources.contains(&r),
                "source_record_not_bound"
            );
            if !sources.contains(&r) {
                sources.push(r);
            }
        }
        for r in facts.visible_inputs.values() {
            if !sources.contains(r) {
                sources.push(r.clone());
            }
        }
        ensure!(
            sources.len() <= 1024
                && sources
                    .iter()
                    .all(|r| r.run_id == facts.run_id && r.validate().is_ok()),
            "source_basis_invalid"
        );
        if let Err(error) = controller.preauthorize(&active, &sources).await {
            return Err(crate::review_source_check::undecided(&error).unwrap_or(error));
        }
        let layout = runtime.cleanup_manifest();
        let process = identity_receipt(&layout.controller);
        let directories: Vec<_> = layout
            .directories
            .into_iter()
            .map(|d| DirectoryIdentity {
                path: d.path,
                device: d.device,
                inode: d.inode,
            })
            .collect();
        let config = client::ClientConfig {
            schema: "execution_source_broker_v1".into(),
            scope_id: runtime.scope_id().into(),
            controller_epoch: controller.epoch(),
            socket_path: runtime.socket_path(),
            controller_pid: process.pid,
            controller_uid: process.uid,
            controller_start_seconds: process.start_seconds,
            controller_start_micros: process.start_micros,
            controller_audit_token: identity::own_token()?,
        };
        let listener = UnixListener::bind(&config.socket_path)?;
        {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o400)
                .open(runtime.config_path())?;
            file.write_all(&serde_json::to_vec(&config)?)?;
        }
        let attachment = SourceBrokerAttachment::from_installation(&runtime, bridge)?;
        let record = ScopeRecord::prepare(
            controller,
            active,
            RuntimeLayout {
                version: layout.version,
                scope_id: layout.scope_id,
                lifetime_label: layout.lifetime_label,
                runtime_root: layout.runtime_root,
                controller: process,
                directories: directories
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("source_layout_invalid"))?,
            },
        )
        .await?;
        let (close, rx) = watch::channel(false);
        let scope = Arc::new(Self {
            record: Arc::new(record),
            durable_closed: std::sync::atomic::AtomicBool::new(false),
            prompt_admitted: std::sync::atomic::AtomicBool::new(false),
            epoch: controller.epoch(),
            runtime,
            request: request.clone(),
            sources,
            proof: OnceLock::new(),
            close,
            #[cfg(test)]
            hooks: Default::default(),
            operations: Arc::new(Semaphore::new(4)),
            listener: Default::default(),
        });
        let task = tokio::spawn(server::listen(Arc::downgrade(&scope), listener, rx));
        *scope
            .listener
            .try_lock()
            .expect("scope has not been published") = Some(task);
        Ok((scope, attachment))
    }

    fn live(&self) -> Result<&ObservedSourceConfinement> {
        self.proof
            .get()
            .filter(|p| p.is_active() && !*self.close.borrow())
            .context("source_channel_closed")
    }

    pub async fn revoke(&self) -> Result<()> {
        self.runtime.revoke();
        self.close.send_replace(true);
        let revoked = self.record.revoke().await;
        {
            // Keep the handle in place while awaiting so cancellation or another
            // concurrent revoke can resume this drain.
            let mut listener = self.listener.lock().await;
            if let Some(task) = listener.as_mut() {
                task.await?;
                listener.take();
            }
        }
        let _physical = self.operations.acquire_many(4).await?;
        revoked?;
        self.durable_closed
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }
}

impl Drop for ExecutionBrokerScope {
    fn drop(&mut self) {
        self.runtime.revoke();
        self.close.send_replace(true);
        // Covers cancellation between published preparation and handing the observer to ACP.
        // On process loss, the next controller atomically closes any surviving DB receipt.
        if !self
            .durable_closed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let record = self.record.clone();
                handle.spawn(async move{
                    if let Err(error)=record.revoke().await{
                        tracing::error!(scope_id=record.scope_id(),%error,"source_scope_drop_revoke_failed");
                    }
                });
            }
        }
    }
}

#[async_trait::async_trait]
impl SourceConfinementObserver for ExecutionBrokerScope {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        let manifest = proof.manifest();
        ensure!(
            !*self.close.borrow()
                && Arc::ptr_eq(&self.runtime, proof.runtime())
                && proof.is_active()
                && manifest.matches_request(&self.request)?,
            "source_observation_mismatch"
        );
        self.record
            .record_observation(&ObservationReceipt {
                identity: identity_receipt(proof.identity()),
                scope_id: manifest.scope_id.clone(),
                lifetime_label: manifest.lifetime_label,
                provider: manifest.provider.clone(),
                agent_execution_id: manifest.agent_execution_id,
                cwd: manifest.cwd.clone(),
                profile_sha256: manifest.profile_sha256.clone(),
                runtime_sha256: manifest.runtime_sha256.clone(),
                args_sha256: manifest.args_sha256.clone(),
                session_configuration_sha256: manifest.session_configuration_sha256.clone(),
                environment_hmac_sha256: manifest.environment_hmac_sha256.clone(),
                prompt_blocks_sha256: manifest.prompt_blocks_sha256.clone(),
                request_sha256: manifest.request_sha256.clone(),
            })
            .await?;
        ensure!(
            !*self.close.borrow() && proof.is_active(),
            "source_channel_closed"
        );
        self.proof
            .set(proof)
            .map_err(|_| anyhow::anyhow!("source_observation_already_bound"))
    }
    async fn before_prompt(&self, request: &ExecutionRequest) -> Result<()> {
        ensure!(
            self.live()?.manifest().matches_request(request)?,
            "source_prompt_changed"
        );
        self.record.admit_sources(&self.sources).await?;
        self.live()?;
        self.prompt_admitted
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: acp::source_confinement::PromptHandoff<'_>) -> Result<acp::source_confinement::PromptProgress> {
        self.record.with_handoff(&self.sources, || {
            ensure!(handoff.belongs_to(self.live()?), "source_prompt_handoff_mismatch");
            ensure!(self.prompt_admitted.load(std::sync::atomic::Ordering::Acquire), "source_prompt_not_admitted");
            handoff.try_write()
        }).await
    }
    async fn revoked(&self, _: &str) {
        if let Err(error) = self.revoke().await {
            tracing::error!(scope_id=self.record.scope_id(),%error,"source_scope_durable_revoke_failed");
        }
    }
}

async fn read_payload(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let len = stream.read_u32().await? as usize;
    ensure!(len > 0 && len <= FRAME_LIMIT, "source_frame_out_of_bounds");
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(bytes)
}
async fn write_frame(stream: &mut UnixStream, tag: u8, bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= FRAME_LIMIT,
        "source_frame_out_of_bounds"
    );
    let mut header = [tag; 5];
    header[1..].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
    stream.write_all(&header).await?;
    stream.write_all(bytes).await?;
    Ok(())
}
