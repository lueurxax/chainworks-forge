#![cfg(unix)]

use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};

use acp::{
    adapters::{
        ollama_text::{PINNED_MODEL, PROVIDER},
        AcpLaunchObserver, AcpLaunchedProcess,
    },
    input_context::InputManifest,
    AcpRuntimeManager, ExecutionRequest,
};
use anyhow::{ensure, Result};
use domain::{
    agent::AgentStatus,
    ids::{AgentExecutionId, RunId, StageExecutionId},
};
use serde_json::json;

#[tokio::test]
async fn production_manager_advertises_bounded_ollama_without_enabling_stock_codex() {
    let manager = AcpRuntimeManager::new();
    assert!(manager.supports_p114_enforced_permissions(PROVIDER).await);
    assert!(!manager.supports_p114_enforced_permissions("codex").await);
}

#[derive(Default)]
struct Observed(AtomicU8);

#[async_trait::async_trait]
impl AcpLaunchObserver for Observed {
    async fn provider_process_launched(&self, _: AcpLaunchedProcess) -> Result<()> {
        anyhow::bail!("bounded model invocation spawned a process")
    }

    async fn bounded_model_api_admitted(&self) -> Result<()> {
        ensure!(self.0.swap(1, Ordering::SeqCst) == 0);
        Ok(())
    }

    async fn bounded_model_api_finished(&self) -> Result<()> {
        ensure!(self.0.swap(2, Ordering::SeqCst) == 1);
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires the reviewed local Ollama model already installed at 127.0.0.1:11434"]
async fn production_manager_accepts_one_real_digest_selected_local_model_turn() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let run = RunId::new();
    let mut request: ExecutionRequest = serde_json::from_value(json!({
        "run_id": run, "agent_execution_id": AgentExecutionId::new(),
        "stage_execution_id": StageExecutionId::new(), "stage_id":"state_5_proposal_refined",
        "agent_id": "proposal_writer", "provider": PROVIDER, "model": PINNED_MODEL,
        "workspace_root": workspace.path(), "p079_repair_canonical_paths": [],
        "prompt": "Return exactly this JSON object and nothing else: {\"CHAINWORKS_OUTPUT\":{\"proposal_current\":\"P114_OLLAMA_OK\",\"proposal_revision_summary\":\"summary\",\"proposal_feedback_coverage\":{\"items\":[]}}}",
    }))?;
    request.input_manifest = Some(InputManifest::from_workflow_records(run, vec![]));
    let observer = Arc::new(Observed::default());
    let result = AcpRuntimeManager::new()
        .execute_with_launch_observer(request, observer.clone())
        .await?;
    assert_eq!(observer.0.load(Ordering::SeqCst), 2);
    assert_eq!(result.status, AgentStatus::Completed);
    assert_eq!(result.discovered_artifacts.len(), 3);
    let proposal = result
        .discovered_artifacts
        .iter()
        .find(|output| output.name == "proposal_current")
        .unwrap();
    assert_eq!(proposal.content, b"P114_OLLAMA_OK");
    let receipt = result.runtime_receipt.unwrap();
    assert_eq!(receipt.transport_family, "bounded_model_api");
    assert!(receipt.provider_session_id.is_none());
    assert!(receipt.handshake.prompt_sent_at_ms.is_some());
    assert!(receipt.handshake.terminal_response_at_ms.is_some());
    let usage = result.usage.unwrap();
    assert!(usage.input_tokens.is_some_and(|tokens| tokens > 0));
    assert!(usage.output_tokens.is_some_and(|tokens| tokens > 0));
    println!(
        "production bounded model receipt: provider={PROVIDER}, usage={usage:?}, handshake={:?}",
        receipt.handshake
    );
    Ok(())
}
