//! Local inference with no model-facing tools, files, shell, or credentials.
mod http;
#[cfg(unix)]
mod output;
#[cfg(unix)]
mod private_files;

use std::{
    net::{Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    adapters::{AcpAdapter, AcpLaunchObserver},
    prompt_observation, AcpCompletionCaptureSource, AcpCompletionCaptureStatus,
    AcpCompletionTextCaptureMetadata, AcpExecutionError, AcpRuntimeReceipt, ExecutionRequest,
    ExecutionResult, UsageSnapshot,
};

pub const PROVIDER: &str = "ollama_text";
pub use domain::provider::OLLAMA_TEXT_PINNED_MODEL as PINNED_MODEL;
const MAX_CATALOG: usize = 2 * 1024 * 1024;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_PROMPT: usize = 192 * 1024;
const CONTEXT_TOKENS: i64 = 65_536;
// Includes local service queue time as well as inference for the frozen model.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(900);

pub struct OllamaTextAdapter {
    endpoint: SocketAddr,
}

impl Default for OllamaTextAdapter {
    fn default() -> Self {
        Self {
            endpoint: (Ipv4Addr::LOCALHOST, 11434).into(),
        }
    }
}

#[async_trait::async_trait]
impl AcpAdapter for OllamaTextAdapter {
    fn provider_name(&self) -> &str {
        PROVIDER
    }
    fn bounded_ollama_text(&self) -> Option<&OllamaTextAdapter> {
        Some(self)
    }
    fn p114_enforces_permissions(&self) -> bool {
        cfg!(unix)
    }
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<CatalogModel>,
}
#[derive(Deserialize)]
struct CatalogModel {
    model: String,
    digest: String,
}
#[derive(Deserialize)]
struct Completion {
    model: String,
    done: bool,
    done_reason: String,
    message: ModelMessage,
    prompt_eval_count: Option<i64>,
    eval_count: Option<i64>,
    error: Option<serde_json::Value>,
}
#[derive(Deserialize)]
struct ModelMessage {
    role: String,
    content: String,
    #[serde(default)]
    tool_calls: Vec<serde_json::Value>,
}

struct Evidence {
    started: Instant,
    wall_started: String,
    admitted: bool,
    attempted: bool,
    flushed_at: Option<u64>,
    terminal_at: Option<u64>,
}
impl Evidence {
    fn receipt(&self, req: &ExecutionRequest, error: Option<&str>) -> AcpRuntimeReceipt {
        AcpRuntimeReceipt {
            schema_version: 1,
            transport_family: "bounded_model_api".into(),
            provider: PROVIDER.into(),
            model: req.model.clone(),
            provider_session_id: None,
            session_generation_id: None,
            status: if error.is_some() {
                "failed"
            } else {
                "completed"
            }
            .into(),
            failure_phase: error.map(str::to_owned),
            jsonrpc_error_code: None,
            provider_error_message_redacted: error.map(str::to_owned),
            started_at: self.wall_started.clone(),
            completed_at: Some(chrono::Utc::now().to_rfc3339()),
            xcode_shim_injected: false,
            requires_xcode_host_execution: false,
            handshake: crate::AcpRuntimeReceiptHandshake {
                prompt_sent_at_ms: self.flushed_at,
                terminal_response_at_ms: self.terminal_at,
                ..Default::default()
            },
            counters: Default::default(),
            permission_roundtrips: Vec::new(),
            first_events: Vec::new(),
            last_events: Vec::new(),
            claude_diagnostics: None,
            p079_unsafe_continuation: false,
        }
    }
}

impl OllamaTextAdapter {
    pub(crate) async fn execute_observed(
        &self,
        req: ExecutionRequest,
        observer: &dyn AcpLaunchObserver,
    ) -> Result<ExecutionResult> {
        let mut evidence = Evidence {
            started: Instant::now(),
            wall_started: chrono::Utc::now().to_rfc3339(),
            admitted: false,
            attempted: false,
            flushed_at: None,
            terminal_at: None,
        };
        let response =
            tokio::time::timeout(TOTAL_TIMEOUT, self.run(&req, observer, &mut evidence)).await;
        let outcome = match response {
            Ok(Ok(response)) if evidence.started.elapsed() < TOTAL_TIMEOUT => Ok(response),
            Ok(Ok(_)) => Err("ollama_text_response_timeout"),
            Ok(Err(_)) => Err(if evidence.flushed_at.is_some() {
                "ollama_text_result_unusable"
            } else if evidence.attempted {
                "ollama_text_send_unconfirmed"
            } else {
                "ollama_text_preflight_failed"
            }),
            Err(_) if evidence.flushed_at.is_some() => Err("ollama_text_response_timeout"),
            Err(_) if evidence.attempted => Err("ollama_text_send_unconfirmed"),
            Err(_) => Err("ollama_text_preflight_timeout"),
        };
        if evidence.admitted {
            // No background task owns an output descriptor or can publish a
            // result after run() returned or its timeout dropped the future.
            if observer.bounded_model_api_finished().await.is_err() {
                prompt_observation::finished();
                let phase = "ollama_text_finish_receipt_persist_failed";
                return Err(AcpExecutionError::new(
                    phase,
                    Some(evidence.receipt(&req, Some(phase))),
                )
                .into());
            }
        }
        prompt_observation::finished();
        match outcome {
            Ok(mut result) if evidence.started.elapsed() < TOTAL_TIMEOUT => {
                result.runtime_receipt = Some(evidence.receipt(&req, None));
                Ok(result)
            }
            Ok(_) => {
                let phase = "ollama_text_response_timeout";
                Err(AcpExecutionError::new(phase, Some(evidence.receipt(&req, Some(phase)))).into())
            }
            Err(phase) => {
                Err(AcpExecutionError::new(phase, Some(evidence.receipt(&req, Some(phase)))).into())
            }
        }
    }

    #[cfg(not(unix))]
    async fn run(
        &self,
        _req: &ExecutionRequest,
        _observer: &dyn AcpLaunchObserver,
        _evidence: &mut Evidence,
    ) -> Result<ExecutionResult> {
        anyhow::bail!("ollama_text_file_boundary_unavailable")
    }

    #[cfg(unix)]
    async fn run(
        &self,
        req: &ExecutionRequest,
        observer: &dyn AcpLaunchObserver,
        evidence: &mut Evidence,
    ) -> Result<ExecutionResult> {
        let agent = req
            .agent_execution_id
            .context("ollama_text_missing_execution")?;
        ensure!(
            req.provider == PROVIDER
                && req.agent_id == "proposal_writer"
                && req
                    .stage_execution_id
                    .as_deref()
                    .is_some_and(|id| id.parse::<domain::ids::StageExecutionId>().is_ok())
                && req.owner_kind == "stage_execution"
                && req.uses_workflow_records()
                && !req.worktree_write_enabled
                && !req.keep_session_alive
                && !req.reuse_existing_session
                && !req.xcode_shim_injection_signal
                && !req.requires_xcode_host_execution
                && !req.toolchain_go_scope_enabled
                && req.provider_runtime_home.is_none()
                && req.provider_session_id.is_none()
                && req.mcp_servers.is_empty()
                && req.p079_repair_canonical_paths.is_some(),
            "ollama_text_permission_scope"
        );
        // Dispatch only the exact frozen identity. Catalog lookup below must
        // still confirm its digest, including for a pre-upgrade snapshot.
        let model = domain::provider::ollama_text_pin(req.model.as_deref(), true)
            .context("ollama_text_model_pin_required")?;
        ensure!(req.effort.is_none(), "ollama_text_effort_unsupported");
        let (tag, digest) = model.split_once('@').expect("reviewed model pin");
        let mut files = private_files::capture(req)?;
        let prompt = render_prompt(req)?;
        let payload = serde_json::to_vec(&json!({
            "model": digest,
            "messages": [{"role": "user", "content": prompt}],
            "stream": false, "format": "json", "think": false,
            "keep_alive": "10m",
            "options": {"temperature": 0, "seed": 713, "num_ctx": CONTEXT_TOKENS, "num_predict": 6144},
        }))?;
        let catalog = http::request(self.endpoint, None, MAX_CATALOG, evidence).await?;
        verify_catalog(&catalog, tag, digest)?;
        observer.bounded_model_api_admitted().await?;
        evidence.admitted = true;
        let response = http::request(self.endpoint, Some(&payload), MAX_RESPONSE, evidence).await?;
        evidence.terminal_at = Some(evidence.started.elapsed().as_millis() as u64);
        let completion: Completion = serde_json::from_slice(&response)?;
        ensure!(
            completion.error.is_none()
                && completion.done
                && completion.done_reason == "stop"
                && (completion.model == digest || completion.model == tag)
                && completion.message.role == "assistant"
                && completion.message.tool_calls.is_empty()
                && !completion.message.content.trim().is_empty(),
            "ollama_text_terminal_response_rejected"
        );
        let text = completion.message.content;
        let usage = UsageSnapshot {
            input_tokens: completion.prompt_eval_count.filter(|v| *v >= 0),
            output_tokens: completion.eval_count.filter(|v| *v >= 0),
            ..Default::default()
        };
        prompt_observation::received_usage(&usage).await?;
        let mut outputs = output::parse(&text, &req.expected_outputs)?;
        ensure!(
            evidence.started.elapsed() < TOTAL_TIMEOUT,
            "ollama_text_response_timeout"
        );
        if !files.is_empty() {
            private_files::write(&mut files, &mut outputs)?;
        }
        let mut result = ExecutionResult::completed_without_provider_session(agent);
        result.discovered_artifacts = outputs;
        result.pre_prompt_expected_outputs = files.into_iter().map(|file| file.baseline).collect();
        result.usage = Some(usage);
        result.acp_prompt_duration_ms = evidence
            .terminal_at
            .zip(evidence.flushed_at)
            .map(|(end, start)| end.saturating_sub(start));
        result.completion_text_capture = AcpCompletionTextCaptureMetadata {
            capture_status: AcpCompletionCaptureStatus::Captured,
            capture_source: Some(AcpCompletionCaptureSource::TerminalFinalResponse),
            captured_byte_count: text.len() as u64,
            raw_byte_limit: MAX_RESPONSE as u64,
            extraction_input_sha256: Some(format!("sha256:{:x}", Sha256::digest(text.as_bytes()))),
            captured_text: Some(text),
            completion_text_truncated: false,
            extraction_input_truncated: false,
            absence_reason: None,
        };
        Ok(result)
    }
}

fn verify_catalog(bytes: &[u8], tag: &str, digest: &str) -> Result<()> {
    let catalog: Catalog = serde_json::from_slice(bytes)?;
    let mut matching = catalog.models.iter().filter(|model| model.model == tag);
    let entry = matching.next().context("ollama_text_model_not_installed")?;
    ensure!(
        matching.next().is_none()
            && entry
                .digest
                .strip_prefix("sha256:")
                .unwrap_or(&entry.digest)
                == digest.trim_start_matches("sha256:"),
        "ollama_text_model_digest_changed"
    );
    Ok(())
}

fn render_prompt(req: &ExecutionRequest) -> Result<String> {
    let record_bytes = req
        .input_manifest
        .as_ref()
        .and_then(crate::input_context::InputManifest::workflow_records)
        .unwrap_or_default()
        .iter()
        .map(|record| record.content.len())
        .sum::<usize>();
    ensure!(
        record_bytes + req.prompt.len() <= MAX_PROMPT,
        "ollama_text_input_limit"
    );
    let mut prompt = String::new();
    for block in crate::input_context::prompt_blocks(req) {
        let text = block["text"]
            .as_str()
            .context("ollama_text_input_rendering")?;
        ensure!(
            text.len() + 2 <= MAX_PROMPT.saturating_sub(prompt.len()),
            "ollama_text_input_limit"
        );
        prompt.push_str(text);
        prompt.push_str("\n\n");
    }
    if !req.expected_outputs.is_empty() {
        let instruction = "Return the complete content of each requested output in the CHAINWORKS_OUTPUT JSON object. The caller owns file writes. Return content only, with no paths, file references, or tool calls.";
        ensure!(
            instruction.len() <= MAX_PROMPT.saturating_sub(prompt.len()),
            "ollama_text_input_limit"
        );
        prompt.push_str(instruction);
    }
    Ok(prompt)
}

#[cfg(all(test, unix))]
mod tests;
